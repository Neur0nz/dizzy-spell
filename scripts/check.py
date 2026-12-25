"""Run the checks of one tier. Each tier includes the one before it.

Usage, from the repository root:
    python scripts/check.py fast            # before each commit you push: about a minute
    python scripts/check.py gate            # once per pull request, when it is ready
    python scripts/check.py deep            # nightly, or before a release
    python scripts/check.py gate --all      # every gate step, whatever the diff touches
    python scripts/check.py gate --base origin/main   # everything since main, for a release
    python scripts/check.py gate --only miri,bench
    python scripts/check.py list            # every step, its tier, what it checks and wakes it
    python scripts/check.py gate --serial   # one step at a time, output as it comes
    python scripts/check.py gate --jobs 2   # leave the other cores to something else

`list` says what each step checks; the reasons and measurements are beside each step in
`steps`, and docs/verification/harness.md has what the checks guarantee together.

Fast and gate steps run only when the branch changes a file they can see: the diff from where
it left `origin/integration` or `origin/main`, whichever is nearer, or from `--base REF`, plus
uncommitted and untracked files. A step that builds crates wakes for them and the crates under
them (`built_from`). A change to Cargo.toml, Cargo.lock, rust-toolchain.toml or this script
wakes every step, and so does a base that cannot be found. `--all` turns the scoping off; deep
never scopes. A step that does not run is reported as skipped, with the reason, never as
passed.

Steps run side by side, as a graph (`schedule`): a step's commands run in order, and another
step's command starts when the machine has a core idle, enough memory, and no running command
uses its build directory (cargo would make it wait on that directory's lock). Builds rarely
keep every core busy (one large crate, linking, a test binary's slowest test), and Miri,
callgrind and loom's model run on one thread each, so the gaps one step leaves are filled with
another's work. `--jobs N` (or CHECK_JOBS) sets the cores the gate may keep busy, default all;
`--mem MiB` the memory its commands may hold, default 80% of what is available at the start;
`--serial` runs one step at a time in the listed order, as before 2026-12-06, and so does a
machine whose load cannot be read. A failure stops the other steps unless `--keep-going`:
those it kills are reported as stopped, and one that fails on its own at the same time as
failed. Each step's output is held and printed if it fails (always, with CHECK_VERBOSE=1); a
lone step, a step that runs alone (perf, whose report is its purpose) and every step of a run
one at a time print as they go. At the end the run reports its wall time, the CPU
seconds the machine was busy and its peak memory in use.

Every step's wall time is appended to .timings/waits.tsv (utc_iso, tier,
step, wall_seconds, exit_code, git_short_sha, cold_or_warm, cpu_seconds, largest_process_mib)
so the time spent waiting on checks can be totalled. A step is cold when one of its build
directories holds no build of it yet (no `.check-<step>` file there from a passing run).
"""

import argparse
import collections
import fnmatch
import json
import os
import queue
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from target import ROOT, target_env, temp_dir  # noqa: E402
from waits import LOG, log  # noqa: E402

TIERS = ['fast', 'gate', 'deep']
FUZZ_TARGETS = ['names', 'rows', 'file_changes', 'folder_changes', 'parse', 'crafted_open',
                'crafted_open_attrs', 'crafted_open_pages', 'crafted_tiny', 'content',
                'processes', 'programs', 'sums']
# Longest input per fuzz target, default 64 bytes. `content` reads whole documents: its corpus
# starts from real PDFs and Office files (scripts/content_seeds.py).
FUZZ_MAX_LEN = {'content': 1 << 20, 'processes': 512}
# These two work on threads of their own, one of which may still be ending as leaks are looked for.
FUZZ_FLAGS = {'crafted_tiny': ['-detect_leaks=0'], 'sums': ['-detect_leaks=0']}
# The modules that hold unsafe code: scan and vector in index-names, all of index-cell, and in
# procs the one that reads Windows' list of processes.
MIRI_NAMES = 'index-names=scan::,vector::'
AVX2 = '-C target-feature=+avx2,+bmi1,+popcnt'

# What wakes a step: glob patterns over the paths the branch changes. A change to any of
# EVERYTHING wakes every step. Steps with no patterns of their own run for any change to code.
EVERYTHING = ['Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', 'scripts/check.py',
              'scripts/ptest.py', 'scripts/waits.py', 'scripts/target.py',
              'scripts/memlimit.py', '.config/nextest.toml']
CODE = ['crates/*', 'fuzz/*', 'bench/*', '*.rs', '*/Cargo.toml']
# index-core's library: its own sources and those of the crates split out of it (2026-12-06),
# the name side and the publishing cell, which it re-exports.
LIB = ['crates/index-core/src/*', 'crates/index-names/src/*', 'crates/index-cell/src/*']
UNSAFE = ['crates/index-names/src/scan*', 'crates/index-names/src/vector*',
          'crates/index-cell/src/*', 'crates/procs/src/entries.rs']
# Miri wakes for the unsafe modules and for what their SAFETY arguments rely on: the arena
# padding of dict.rs, MAX_NEEDLE in needle.rs and the separator of fold.rs.
MIRI = UNSAFE + ['crates/index-names/src/dict*', 'crates/index-names/src/needle*',
                 'crates/index-names/src/fold*', 'crates/index-names/Cargo.toml',
                 'crates/index-cell/Cargo.toml']
# Loom builds the publishing cell's crate under --cfg loom, and nothing else.
LOOM = ['crates/index-cell/*']
# The threaded parts with `shuttle_tests`, and what their schedules run through.
SHUTTLE = ['crates/index-core/src/thread.rs', 'crates/index-core/src/pager.rs',
           'crates/ingest/src/flight.rs', 'crates/engine/src/content.rs',
           'crates/testkit/src/shuttle.rs']
# The tree and the generator both gates measure on.
CORPUS = ['crates/testkit/src/corpus.rs', 'crates/testkit/src/lib.rs']
BENCH = ['crates/index-core/examples/gate_bench.rs', 'bench/*',
         'scripts/bench_gate.py'] + CORPUS + LIB
# What decides which pages a query reads and when: the pager, the device model, the row
# side's read-ahead, the store's files and Tiny's, and also the budget (the cache's size), the snapshot's query dispatch and the base's layout. So any
# index-core library file wakes it, as for the bench step: it runs in about 3 s, and its
# build is the gate profile's library, which test-release has built already.
DISK = ['crates/index-core/examples/disk_gate.rs', 'bench/disk_baseline.json',
        'scripts/disk_gate.py'] + CORPUS + LIB


def workspace():
    """What `cargo metadata` says of the workspace's crates."""
    return json.loads(subprocess.run(
        ['cargo', 'metadata', '--no-deps', '--format-version', '1'], stdout=subprocess.PIPE,
        text=True, check=True).stdout)


def default_members(meta):
    names = {p['id']: p['name'] for p in meta['packages']}
    return [names[i] for i in meta['workspace_default_members']]


def built_from(meta, *names):
    """What wakes a step that builds the targets of the crates `names`: any file of theirs, and
    of each crate under them the parts its dependents compile. Read from the manifests, since
    lists kept by hand missed crates as they came (2026-12-22: a change to smbwalk woke no
    test, one to content not the window that is built on it)."""
    crates = {p['name']: p for p in meta['packages']}
    folder = {n: 'crates/' + os.path.basename(os.path.dirname(p['manifest_path']))
              for n, p in crates.items()}
    under, todo = set(), [(n, True) for n in names]
    while todo:
        name, own = todo.pop()
        for d in crates[name]['dependencies']:
            if d.get('path') and (own or d['kind'] != 'dev') and d['name'] not in under:
                under.add(d['name'])
                todo.append((d['name'], False))
    return [f'{folder[n]}/*' for n in names] + [
        f'{folder[n]}/{part}' for n in sorted(under - set(names))
        for part in ('src/*', 'Cargo.toml', 'build.rs', 'assets/*', 'fonts/*', 'native/*')
        if os.path.exists(f'{folder[n]}/{part}'.removesuffix('/*'))]


def have(tool, probe):
    if shutil.which(tool) is None:
        return False
    return subprocess.run(probe, capture_output=True).returncode == 0


def nightly():
    return have('rustup', ['rustup', 'run', 'nightly', 'rustc', '--version'])


def env(**extra):
    e, _ = target_env()
    e.update(extra)
    return e


class Cmd:
    """One command of a step, with what the scheduler needs to know about it.

    `uses`: the build directories it writes (a cargo profile's directory such as
    target/gate). Two commands that use one directory never run at once: cargo would make
    the second wait on the directory's lock while it counted as running. A use where the
    step has not passed before makes it `cold` in the log (see `marker`). `mem`: about the
    most memory it holds, in MiB, so that the steps started together fit in memory. `first`:
    it gets the cores it asks for before the commands beside it (see `give_way`)."""

    def __init__(self, argv, env=None, uses=(), mem=100, first=False):
        self.argv, self.env, self.uses, self.mem = argv, env, list(uses), mem
        self.first = first


# A start waits this long after the last one, so the machine's load shows the new command.
SETTLE = 5.0
# About how long each step of a cold gate takes with 4 cores to itself (its CPU seconds of
# 2026-12-23 over 4, longer where one test bounds it), to order the steps of a run before
# .timings/waits.tsv has its own times: the longest are offered the cores first.
EST = {'ui': 340, 'test-debug': 235, 'test-release': 230, 'miri': 200, 'windows-ui': 130,
       'shuttle': 130, 'window': 90, 'content': 80, 'android-ui': 60, 'fuzz-check': 35,
       'loom-small': 30, 'faultfs': 25, 'windows': 20, 'clippy': 20, 'android': 15,
       'content-lint': 15, 'ocr': 110, 'bench': 12, 'disk': 4, 'memory': 4}


# What each step checks, for `check.py list`: the one place that says so.
ABOUT = {
    'fmt': 'rustfmt over the workspace',
    'test-debug': 'the tests of the default members, a tenth of the property-test cases',
    'testkit': 'the tests of the test helpers themselves',
    'appcore': "the tests of the window's logic",
    'content': 'the tests of the search inside files, helper processes and all',
    'bench-runs': 'the self-test of the script that repeats a benchmark',
    'third-party': 'the self-test of the script that writes the release licence notices',
    'bench-history': 'the self-tests of the bench history and the device calibration',
    'typos': 'the spelling of code and docs',
    'layers': "index-core's modules import only from the layers under them",
    'mutation-texts': 'every break in scripts/mutations.py still finds its text',
    'checks': 'every crate has a step that tests it and steps that lint it, and shares its build',
    'clippy': 'clippy on the default members and testkit',
    'test-release': 'the same tests optimized, all cases, each process held to 1 GiB',
    'doctest': 'the doctests',
    'ui': 'clippy and tests of the window, the preview and the patched renderer and window loop',
    'window': 'frames and messages of a scripted session in the real window',
    'faultfs': 'read faults through FUSE: queries end, damage is noticed, the engine rebuilds',
    'ntfs3g': 'the reader of NTFS file tables finds what listing a mounted volume finds',
    'loom-small': 'every interleaving of a small model of the publishing cell',
    'shuttle': 'random schedules of the queue, the pager, the share gate and the content scan',
    'miri': 'the unsafe modules in Miri, scalar and AVX2, and the publishing cell',
    'memory': "the index's count of its memory is within 15% of the process's, at 1M entries",
    'windows': 'clippy for Windows on the core, the command line and testkit',
    'windows-ui': 'clippy for Windows on the window, the preview and the search inside files',
    'android': "the window's logic compiles for Android",
    'android-ui': 'clippy for Android on the window and the activity library',
    'content-lint': 'clippy on the search inside files',
    'ocr': 'clippy and tests of the reader of scanned pages, with Tesseract built from source',
    'deny': 'advisories, licences and sources of every dependency',
    'fuzz-check': 'the fuzz targets compile',
    'bench': 'instruction counts of fixed work against bench/baseline.json',
    'disk': 'pages read and modeled device time against bench/disk_baseline.json',
    'test-soak': 'the release tests with twenty times the cases',
    'fuzz': 'every fuzz target for FUZZ_SECONDS each (default 300)',
    'loom-full': 'the full models of the publishing cell',
    'kani': 'the proofs',
    'mutations': 'the tests notice every break of scripts/mutations.py',
    'perf': 'wall clock and memory at 1M entries, saved to .timings/perf; never fails on a time',
}


class Step:
    """One check: its commands run one after another, stopping at the first failure. Steps
    run side by side as the machine has room (see `schedule`). A plain (command, environment)
    pair is a Cmd that uses no build directory and about 100 MiB."""

    def __init__(self, tier, name, cmds, wakes=CODE, skip=None, cwd=None, alone=False,
                 covered_by=None):
        self.tier, self.name, self.wakes, self.skip, self.cwd = tier, name, wakes, skip, cwd
        self.about = ABOUT[name]
        # `covered_by`: a step that does all this one does; it does not run beside it.
        self.covered_by = covered_by
        # `alone`: nothing else runs beside it (it edits the sources, or times wall clock).
        self.alone = alone
        self.cmds = [c if isinstance(c, Cmd) else Cmd(*c) for c in cmds]


def steps():
    s = []
    meta = workspace()
    # The crates a cargo command without `-p` builds. The window's logic has a step of its own,
    # so that a change to it alone does not run the index's tests.
    members = default_members(meta)
    core = built_from(meta, *(m for m in members if m != 'dizzy-appcore')) + \
        ['fuzz/regressions/*']
    tokens = ['docs/design/tokens.json']  # compiled into the tests of appcore and the window
    # Its start screen's colours are the window's: a test of appcore compares them.
    start = 'crates/android/app/src/main/res/values*'
    fast = env(PROPTEST_SCALE='0.1')
    test = [sys.executable, 'scripts/ptest.py']
    # The build directories the commands write (Cmd.uses) and about the most memory each
    # holds in MiB (Cmd.mem): the machine's peak while each step ran alone in a cold gate on
    # 2026-12-06, less the 0.5 GiB in use before it, rounded up.
    _, target = target_env()
    debug, gate = os.path.join(target, 'debug'), os.path.join(target, 'gate')
    s.append(Step('fast', 'fmt', [(['cargo', 'fmt', '--all', '--check'], None)],
                  wakes=CODE))
    s.append(Step('fast', 'test-debug', [Cmd(test, fast, [debug], 1600)], wakes=core))
    # testkit is outside default-members, so test-debug never ran its own tests: a counting
    # allocator test failed on every run for a while unnoticed (2026-12-05).
    # Its tests build in seconds once the workspace is built.
    s.append(Step('fast', 'testkit', [Cmd(['cargo', 'test', '-p', 'testkit', '-q'], fast,
                                                  [debug], 600)],
                  wakes=built_from(meta, 'testkit')))
    # The window's logic (crates/appcore): its own tests, in seconds once the engine is built.
    # In default-members, so test-debug runs them when the core changes.
    s.append(Step('fast', 'appcore', [Cmd(['cargo', 'test', '-p', 'dizzy-appcore', '-q'],
                                          fast, [debug], 600)],
                  wakes=['crates/appcore/*', start] + tokens, covered_by='test-debug'))
    # The content crate's tests, helper processes and all: about 10 s once built, 75 s cold
    # (hayro, zstd) on 4 cores (2026-12-07).
    s.append(Step('fast', 'content', [Cmd(['cargo', 'test', '-p', 'dizzy-content', '-q'],
                                          fast, [debug], 600)],
                  wakes=built_from(meta, 'dizzy-content') + ['fuzz/regressions/content/*']))
    # The median-of-runs script the benchmarks are repeated with: its self-test is pure
    # Python and takes well under a second, and a wrong merge would skew every repeated bench.
    s.append(Step('fast', 'bench-runs', [([sys.executable, 'scripts/bench_runs.py',
                                           '--self-test'], None)],
                  wakes=['scripts/bench_runs.py', 'scripts/bench_record.py']))
    # The bench history's record parser, its git saving (into a scratch repository) and its
    # noise rule, and the DiskSpd-to-device-model converter: pure Python, under 1 s
    # together on 2026-12-05. A wrong parse would file every later run under wrong names.
    s.append(Step('fast', 'bench-history', [
        ([sys.executable, 'scripts/bench_history.py', '--self-test'], None),
        ([sys.executable, 'scripts/disk_calibrate.py', '--self-test'], None)],
        wakes=['scripts/bench_history.py', 'scripts/bench_record.py', 'scripts/disk_calibrate.py',
               'scripts/perf_report.py', 'scripts/bench_gate.py']))
    # The licence notices of a release (scripts/third_party.py): pure Python, no cargo call.
    s.append(Step('fast', 'third-party', [([sys.executable, 'scripts/third_party.py',
                                            '--self-test'], None)],
                  wakes=['scripts/third_party.py']))
    # index-core's modules keep to the layers of the planned crate split (scripts/layers.py),
    # so that each later move is only a move. Pure Python, about 0.1 s; added 2026-12-06 with
    # the seams it guards, since an upward edge costs a refactor once a crate line is real.
    s.append(Step('fast', 'layers', [([sys.executable, 'scripts/layers.py'], None)],
                  wakes=LIB + ['scripts/layers.py']))
    # The spell check of _typos.toml, a second over the whole tree. The job in ci.yml is off
    # while the repository is private, so until 2026-12-22 nothing ran it.
    s.append(Step('fast', 'typos', [(['typos'], None)], wakes=['*'],
                  skip=None if shutil.which('typos') else
                  'needs typos (`cargo install --locked typos-cli`)'))
    # That each hand-written break of scripts/mutations.py still finds the text it breaks, 0.1 s.
    # Added 2026-12-22: three had named files that moved on 2026-12-06, and deep crashed on the
    # first of them ever since; two pull requests before that had repaired drifted texts by hand.
    s.append(Step('fast', 'mutation-texts', [([sys.executable, 'scripts/mutations.py',
                                               '--check'], None)],
                  wakes=LIB + ['scripts/mutations.py']))
    # That the steps below test and lint every crate of the workspace (`unchecked`). Added
    # 2026-12-22: smbwalk, which ships in the Windows app, was tested by no step, and the
    # window's Windows code compiled by none, until someone read the lists. Since 2026-12-23
    # also that no step builds the index a second time (`split_builds`); 1.5 s in all.
    s.append(Step('fast', 'checks', [([sys.executable, 'scripts/check.py', '--self-test'], None)],
                  wakes=['*/Cargo.toml']))

    s.append(Step('gate', 'clippy', [Cmd(['cargo', 'clippy', *also, '--all-targets', '-q', '--',
                                          '-D', 'warnings'], env(), [debug], 1000)
                                     for also in ([], ['-p', 'testkit'])],
                  wakes=built_from(meta, *members, 'testkit')))
    # Optimized tests in the `gate` profile: release without LTO and with 16 codegen units.
    # On 2026-12-04 its rebuild after an index-core edit took 35 s against 70 s for
    # `--release`, and the tests ran as fast (48 s against 57 s). The LTO release binary is
    # still built by the benchmark step and by the release workflow.
    # Each test binary (each test, when ptest.py runs them through cargo-nextest) runs under an
    # OS memory limit (scripts/memlimit.py: a cgroup on Linux, a job object on Windows), an
    # oracle that no test process grows past it. Under nextest on 2026-12-06 the largest test
    # peaked at 350-383 MiB and the whole run at 984 MB, against 1,364 MB for the binaries. Peaks on
    # 2026-12-05 were at most 310 MiB (the ingest tests, page cache included); the limit is
    # loose until the RAM limit gives the index a budget to hold tests to.
    s.append(Step('gate', 'test-release',
                  [Cmd(test + ['--profile', 'gate', '--memlimit', '1G'], None, [gate], 1600)],
                  wakes=core))
    # ptest skips doctests. They hold a compile_fail check (in index-cell) that a cell Reader is not Sync.
    s.append(Step('gate', 'doctest', [Cmd(['cargo', 'test', '--doc', '-q'], env(), [debug], 800)],
                  wakes=core))
    ui = built_from(meta, 'dizzy-ui', 'dizzy-preview') + ['vendor/*'] + tokens
    # The window crate is outside default-members, so nothing else builds it. Its tests build
    # in profile `ui-test` (opt-level 0; see Cargo.toml): 107 s from cold against 245 s in dev
    # on 2026-12-06, and they run in about 10 s.
    # The preview decoders (crates/preview) are built only by the window, so they check here.
    s.append(Step('gate', 'ui', [
        Cmd(['cargo', 'clippy', '-p', 'dizzy-ui', '-p', 'dizzy-preview', '--all-targets', '-q',
             '--', '-D', 'warnings'], env(), [debug], 1800),
        Cmd(test + ['--profile', 'ui-test', '-p', 'dizzy-ui', '-p', 'dizzy-preview',
                    # The patched renderer and window loop (vendor/README.md): whether a
                    # partial redraw is the full one, and the software renderer's frame pace.
                    # About 10 s to run beside the others; nothing else sees a stale pixel.
                    '-p', 'iced_tiny_skia', '-p', 'iced_winit', '-p', 'iced_wgpu',
                    '-p', 'iced_graphics', '-p', 'cryoglyph'], None,
            [os.path.join(target, 'ui-test')], 1800)],
        wakes=ui))
    # The window's speed: a scripted session in the real window on a screen of its own, whose
    # frames, messages and views are counted against bench/window_baseline.json
    # (scripts/window_speed.py, docs/perf/window.md). Added 2026-12-22 straight at the gate:
    # that day three pull requests fixed redraws nothing had seen (a pointer move drew every
    # row again, one window's scroll drew the other), each measured by hand. Counts only, so a
    # busy machine does not fail it. The session takes 25 s, mostly waiting for the window to
    # rest; the build shares profile `ui-test` with the step above and adds about a minute cold.
    no_screen = [t for t in ('Xvfb', 'xdotool') if not shutil.which(t)]
    s.append(Step('gate', 'window', [
        Cmd([sys.executable, 'scripts/window_speed.py', '--self-test'], None),
        # `first`: its counts are of a window that keeps up. On 2026-12-23, once builds after an
        # edit took seconds, the session ran beside two test suites and drew 25 frames for 20.
        Cmd([sys.executable, 'scripts/window_speed.py', '--check'], None,
            [os.path.join(target, 'ui-test')], 1800, first=True)],
        wakes=ui + ['scripts/window_speed.py', 'bench/window_baseline.json'],
        skip=f'needs {" and ".join(no_screen)}' if no_screen else None))
    # Read faults through a FUSE file system (crates/faultfs, docs/perf/faultfs.md): EIO,
    # short, flipped and stalled reads of a saved index and a tiny file, a file replaced while
    # open, the engine's rebuild. Outside default-members, so nothing else builds it. On
    # 2026-12-05 (4 cores, shared) its 18 tests ran in 3-5 s side by side and the whole step,
    # clippy included, took 10-11 s after an edit to pager.rs, well under a minute, so it runs
    # at the gate rather than deep. It earned its place at once: its stall test found that a
    # cancelled tiny count read on through every candidate page. FAULTFS_REQUIRE=1: a mount
    # that fails where /dev/fuse exists is a failure, not a skip.
    linux_fuse = sys.platform.startswith('linux') and os.path.exists('/dev/fuse')
    s.append(Step('gate', 'faultfs', [
        Cmd(['cargo', 'clippy', '-p', 'faultfs', '--all-targets', '-q', '--', '-D', 'warnings'],
            env(), [debug], 1000),
        Cmd(test + ['-p', 'faultfs'], env(FAULTFS_REQUIRE='1'), [debug], 1900)],
        wakes=built_from(meta, 'faultfs'), skip=None if linux_fuse else 'needs Linux with /dev/fuse'))
    # The reader of NTFS's file table (crates/mft) against volumes that mkntfs makes and ntfs-3g
    # writes, in three cluster sizes; its unit tests read only images it lays out itself. 5 s of
    # tests on 2026-12-23. It earned its place at once: folders with no shared access rules,
    # as ntfs-3g makes them, were left out with all below them.
    s.append(Step('gate', 'ntfs3g', [
        Cmd(['cargo', 'test', '-q', '-p', 'mft', '--test', 'ntfs3g', '--', '--ignored'], env(),
            [debug], 400)],
        wakes=built_from(meta, 'mft'),
        skip='needs Linux with /dev/fuse' if not linux_fuse else
        None if shutil.which('mkntfs') and shutil.which('ntfs-3g') else
        'needs ntfs-3g (`apt install ntfs-3g`)'))
    # The small loom model runs at the gate. The two full models (two readers, three publishes,
    # three preemptions) were killed for memory on a 4-core virtual machine on 2026-12-04, so
    # they run in deep, one at a time, on a machine with room for them.
    loom_env = env(RUSTFLAGS='--cfg loom', CARGO_TARGET_DIR='target/loom')
    loom = ['cargo', 'test', '-p', 'index-cell', '--profile', 'gate', '--lib', '-q']
    loom_gate = os.path.join('target', 'loom', 'gate')
    s.append(Step('gate', 'loom-small',
                  [Cmd(loom + ['loom_tests::one_reader_one_pin_two_publishes'], loom_env,
                       [loom_gate], 1300)],
                  wakes=LOOM))
    # Random thread schedules (testkit::shuttle) of the bounded queue, the pager's reads, the
    # share gate and the content scan, all too large for loom. Added 2026-12-22 on the first
    # losses it showed: a stopped content scan could tell a waiter it was not done, unseen by
    # the ordinary tests, and a missed wake-up planted in the queue is found in well under a
    # second. The cold build is nearly all of the step, so it wakes for these files only, and
    # is not optimized: 369 CPU-s in all, against 581 in profile `gate` (2026-12-23), though
    # the same schedules then run for 10 s a crate instead of 5 s in all.
    s.append(Step('gate', 'shuttle',
                  [Cmd(['cargo', 'test', '-p', 'index-core', '-p', 'ingest', '-p', 'engine',
                        '--profile', 'ui-test', '--lib', '-q', 'shuttle_tests'],
                       env(RUSTFLAGS='--cfg shuttle', CARGO_TARGET_DIR='target/shuttle'),
                       [os.path.join('target', 'shuttle', 'ui-test')], 1300)],
                  wakes=SHUTTLE))
    miri_skip = None if nightly() and have('rustup', ['rustup', 'run', 'nightly', 'cargo',
                                                       'miri', '--version']) \
        else 'needs nightly with the miri component'
    # Miri interprets on one thread per process, so scripts/mpool.py runs each test of the
    # forms (scalar, the cell, procs, and AVX2, each in its own target directory) as its own
    # process, longest first, on every core. The two forms' `cargo miri test` side by side took 267 s on
    # 2026-12-06 (4 cores), bounded by the slowest form's tests one after another; one after
    # the other they took 373 s on 2026-12-04.
    s.append(Step('gate', 'miri', [
        Cmd([sys.executable, 'scripts/mpool.py', 'scalar=target/miri=' + MIRI_NAMES,
             'cell=target/miri-cell=index-cell=', 'procs=target/miri-procs=procs=entries::',
             'avx2=target/miri-avx2=' + MIRI_NAMES + '=' + AVX2],
            env(PROPTEST_SCALE='0.02'),
            ['target/miri', 'target/miri-cell', 'target/miri-procs', 'target/miri-avx2'],
            1700)],
        wakes=MIRI + ['scripts/mpool.py'], skip=miri_skip))
    # The index's count of its own memory against what the process holds, at 1M entries made
    # from copies of this checkout, under an OS limit of twice the run's peak (about 150 MB on
    # 2026-12-05). Any ratio more than 15% from 1 fails: the count is what a memory limit
    # will be charged against, so a structure it misses must not slip in. 1M carries more
    # fixed overhead than 10M and 20M, where the ratios are within 8% (PR notes).
    perf = os.path.join(target, 'gate', 'examples', 'perf' + ('.exe' if os.name == 'nt' else ''))
    s.append(Step('gate', 'memory', [
        Cmd(['cargo', 'build', '-q', '--profile', 'gate', '-p', 'engine', '--example', 'perf'],
            env(), [gate], 1000),
        Cmd([sys.executable, 'scripts/memlimit.py', '--limit', '320M', '--', perf, 'memory', '.',
             '1000000', '--tolerance', '0.15'], env(), [gate], 400)],
        wakes=core,
        skip=None if sys.platform.startswith('linux') or os.name == 'nt'
        else 'process memory is read on Linux and Windows only'))
    # The Windows code, checked from here, where only Linux builds otherwise: on 2026-12-05 a
    # Windows run of the RAM-limit benches found perf.rs not compiling there (a Unix-only
    # import) and the benches' memory and warm-up readers Linux-only, and had to patch a
    # scratch copy. First the crates that need no more than the target's standard library
    # (`rustup target add x86_64-pc-windows-gnu`), no linker: the core, the command line, and
    # testkit, whose `bench` module holds the benches' Windows calls. About 10 s warm.
    win = 'x86_64-pc-windows-gnu'
    win_skip = 'runs natively on Windows (clippy)' if os.name == 'nt' else \
        None if have('rustup', ['rustup', 'which', 'rustc']) and win in subprocess.run(
            ['rustup', 'target', 'list', '--installed'], capture_output=True,
            text=True).stdout.split() else f'needs `rustup target add {win}`'
    core_win = [*members, 'testkit']
    app_win = ['dizzy-ui', 'dizzy-preview', 'dizzy-content', 'dizzy-ocr']

    def clippy_win(names, mem):
        # Build scripts and proc macros build for the host, in target/debug.
        return Cmd(['cargo', 'clippy', '-q', '--target', win,
                    *(a for n in names for a in ('-p', n)), '--all-targets', '--', '-D',
                    'warnings'], env(), [debug, os.path.join(target, win, 'debug')], mem)

    s.append(Step('gate', 'windows', [clippy_win(core_win, 1000)],
                  wakes=built_from(meta, *core_win), skip=win_skip))
    # Then the app: the window, its preview decoders and the search inside files. That one's
    # zstd is C, and Tesseract C++, so this needs MinGW's compilers too. Added 2026-12-22: Windows is the app's
    # main platform, and until then a type error in the window's 2,000 lines of Windows code
    # passed every tier and stopped the release build, after the tag.
    s.append(Step('gate', 'windows-ui', [clippy_win(app_win, 1800)],
                  wakes=built_from(meta, *app_win) + ['vendor/*'] + tokens,
                  skip=win_skip or (None if shutil.which('x86_64-w64-mingw32-g++') else
                                    'needs a MinGW C++ compiler (`apt install '
                                    'g++-mingw-w64-x86-64`)')))
    # appcore is the Android app's core too, so it must keep building for Android: no toolkit
    # or desktop-only crate may creep into it. A check, not a build: no NDK needed. On
    # 2026-12-07 a cold check of appcore and the engine for aarch64 took 10 s.
    android = 'aarch64-linux-android'
    android_skip = None if have('rustup', ['rustup', 'which', 'rustc']) and android in \
        subprocess.run(['rustup', 'target', 'list', '--installed'], capture_output=True,
                       text=True).stdout.split() else f'needs `rustup target add {android}`'
    s.append(Step('gate', 'android', [Cmd(['cargo', 'check', '-q', '--target', android, '-p',
                                           'dizzy-appcore', '--all-targets'], env(),
                                          [debug, os.path.join(target, android, 'debug')],
                                          800)],
                  wakes=built_from(meta, 'dizzy-appcore') + tokens, skip=android_skip))
    # The window for Android: the window crate and the activity's library, linted for aarch64
    # with NativeActivity, since GameActivity's C++ glue needs the NDK's compiler (the APK is
    # built where the NDK is, crates/android/README.md). Catches desktop-only code that is
    # not gated (tray, hotkey, file manager, folder picker).
    s.append(Step('gate', 'android-ui', [Cmd(['cargo', 'clippy', '-q', '--target', android,
                                              '-p', 'dizzy-ui', '-p', 'dizzy-android',
                                              '--no-default-features', '--features',
                                              'dizzy-android/native', '--', '-D', 'warnings'],
                                             env(), [debug, os.path.join(target, android, 'debug')],
                                             1500)],
                  wakes=built_from(meta, 'dizzy-android') + ['vendor/*'], skip=android_skip))
    # The reader of scanned pages: Tesseract and Leptonica, built from source (vendor/), which
    # takes 100 s of 4 cores cold and nothing after. Microsoft's compiler is tried by ocr.yml.
    s.append(Step('gate', 'ocr', [
        Cmd(['cargo', 'clippy', '-q', '-p', 'dizzy-ocr', '--all-targets', '--', '-D',
             'warnings'], env(), [debug], 1500),
        Cmd(['cargo', 'test', '-q', '-p', 'dizzy-ocr'], env(), [debug], 1500)],
        wakes=built_from(meta, 'dizzy-ocr') + ['vendor/tesseract/*', 'vendor/leptonica/*']))
    s.append(Step('gate', 'content-lint', [Cmd(['cargo', 'clippy', '-q', '-p', 'dizzy-content',
                                                '--all-targets', '--', '-D', 'warnings'],
                                               env(), [debug], 800)],
                  wakes=built_from(meta, 'dizzy-content')))
    # Advisories, licences and sources of every crate in Cargo.lock (deny.toml). The job in
    # ci.yml is off while the repository is private, and by 2026-12-22 nine advisories had
    # piled up behind it.
    s.append(Step('gate', 'deny', [(['cargo', 'deny', '--log-level', 'error', 'check'], None)],
                  wakes=['*/Cargo.toml', 'deny.toml'],
                  skip=None if shutil.which('cargo-deny') else
                  'needs cargo-deny (`cargo install --locked cargo-deny`)'))
    # The fuzz targets, compiled on stable without the sanitizer: they are a workspace of their
    # own, built only by deep, which skips them without nightly and cargo-fuzz. Added
    # 2026-12-22, when their lock file turned out to lack every dependency of the content crate
    # that a target had used since it joined. 75 s cold, 9 s after an index-core edit.
    s.append(Step('gate', 'fuzz-check', [Cmd(['cargo', 'check', '-q', '--manifest-path',
                                              'fuzz/Cargo.toml', '--target-dir', target],
                                             env(), [debug], 1000)],
                  wakes=['fuzz/*'] + built_from(meta, 'index-core', 'engine', 'dizzy-content',
                                                'dizzy-appcore', 'procs', 'testkit')))
    s.append(Step('gate', 'bench', [Cmd([sys.executable, 'scripts/bench_gate.py'], None, [gate],
                                        1000)],
                  wakes=BENCH, skip=None if shutil.which('valgrind') else 'needs valgrind'))
    # Pages read, read ahead and wasted, reads issued and modeled device time of fixed queries
    # on a generated 500k index at the least cache, under the SATA SSD and hard drive models in
    # virtual time (scripts/disk_gate.py, docs/perf/device-model.md). Added 2026-12-05: a
    # read-ahead regression (2-4x the pages, 3-9x slower on a SATA SSD at a 1 MB cache)
    # passed every other gate step and SIM_US runs; these counters showed it at once.
    # About 3 s warm.
    s.append(Step('gate', 'disk', [Cmd([sys.executable, 'scripts/disk_gate.py'], None, [gate],
                                       400)],
                  wakes=DISK))

    # Deep steps: the soak tests and fuzzing run beside the others; the full loom models
    # (killed for memory on a 4-core virtual machine), the mutation run (it edits the
    # sources in place) and the wall-clock baseline run alone.
    s.append(Step('deep', 'test-soak', [Cmd(['cargo', 'test', '--release', '-q'],
                                            env(PROPTEST_SCALE='20'),
                                            [os.path.join(target, 'release')], 2000)]))
    secs = os.environ.get('FUZZ_SECONDS', '300')
    fuzz_skip = None if nightly() and shutil.which('cargo-fuzz') else 'needs nightly and cargo-fuzz'
    s.append(Step('deep', 'fuzz', [Cmd(['cargo', '+nightly', 'fuzz', 'run', t, f'corpus/{t}',
                                        '--', f'-max_total_time={secs}',
                                        f'-max_len={FUZZ_MAX_LEN.get(t, 64)}',
                                        '-timeout=60', *FUZZ_FLAGS.get(t, [])],
                                       None, ['fuzz/target'], 1000)
                                    for t in FUZZ_TARGETS],
                  skip=fuzz_skip, cwd='fuzz'))
    s.append(Step('deep', 'loom-full',
                  [Cmd(loom + ['loom_tests', '--', '--test-threads=1'], loom_env,
                       [loom_gate])], alone=True))
    # Kani proofs, a crate at a time and a harness at a time (cargo kani's default): two
    # CBMC runs side by side were killed for memory on a virtual machine with 15 GB. smbwalk
    # proves its parsers of what a server sends and its sign-in waits and pool growth;
    # ingest its busy waits and the flight controller's bounds (110 s and 103 s).
    s.append(Step('deep', 'kani', [Cmd(['cargo', 'kani', '-p', p], None, [], 6000)
                                   for p in ('index-names', 'smbwalk', 'ingest')],
                  skip=None if shutil.which('cargo-kani') else 'needs kani-verifier'))
    s.append(Step('deep', 'mutations', [([sys.executable, 'scripts/mutations.py'], None)],
                  alone=True))
    # Wall clock and memory at 1M entries (scripts/perf_report.py).
    # Not a pass/fail gate: it saves the run (TSV and a JSON record, docs/perf/history.md)
    # and prints what moved since the last one. Nothing here pushes to the history branch.
    s.append(Step('deep', 'perf', [([sys.executable, 'scripts/perf_report.py', 'run',
                                     '1000000'], None)], alone=True))
    return s


def unchecked():
    """What no fast or gate step does for a crate of the workspace, a line each."""
    meta = workspace()
    done = {'tested': set(), 'linted': set(), 'linted for Windows': set()}
    for argv in (c.argv for st in steps() if st.tier != 'deep' for c in st.cmds
                 if '--doc' not in c.argv and '--cfg' not in (c.env or {}).get('RUSTFLAGS', '')):
        what = 'tested' if 'scripts/ptest.py' in argv or 'test' in argv else \
            None if 'clippy' not in argv else \
            'linted' if '--target' not in argv else \
            'linted for Windows' if 'x86_64-pc-windows-gnu' in argv else None
        if what:
            done[what].update([argv[i + 1] for i, a in enumerate(argv) if a == '-p']
                              or default_members(meta))
    # The Android library has no tests and is linted for Android; faultfs is Linux's FUSE.
    done['linted for Windows'].add('faultfs')
    return [f'{p["name"]} is not {what} by any fast or gate step' for p in meta['packages']
            for what, names in done.items()
            if p['name'] not in names and p['name'] != 'dizzy-android']


def split_builds():
    """The crates under the engine that a step would build a second time in the same directory,
    a line each: cargo keeps a build per set of features, so a crate that is asked for with one
    feature more by one step's crates is compiled again there, and so is all that is built on
    it. On 2026-12-23 that was the whole index, twice in target/gate and in target/debug, for
    `test-support` of index-names and `extra_traits` of libc. Asked of Linux wherever it runs:
    the gate runs there, and Windows has other features. The window is left out: its tests
    build in a directory of their own, and its clippy checks the index a second time."""
    def tree(edges, *names):
        r = subprocess.run(['cargo', 'tree', '--target', 'x86_64-unknown-linux-gnu', '-e', edges,
                            '--prefix', 'none', '-f', '{p}\t{f}',
                            *(a for n in names for a in ('-p', n))],
                           stdout=subprocess.PIPE, text=True, check=True)
        lines = (x.removesuffix(' (*)').split('\t') for x in r.stdout.splitlines() if '\t' in x)
        return {(p.split(' (')[0], f) for p, f in lines}

    under = {p for p, _ in tree('normal', 'engine')}
    usual = {x for x in tree('normal,dev') if x[0] in under}
    return [f'{p} is built with features "{f}" for {name} and otherwise for the default members'
            for name in ('engine', 'dizzy-content', 'faultfs')
            for p, f in sorted(tree('normal,dev', name) - usual) if p in under]


def git(*args):
    r = subprocess.run(['git', *args], capture_output=True, text=True)
    return r.stdout.strip() if r.returncode == 0 else None


def branch_base(ref=None):
    """Where the branch starts, as (the branch it left, commit), or None when unknown: the
    merge base with `ref`, else with origin/integration, or with origin/main where that is
    the later commit (a branch off main, or main's own history past the last batch)."""
    found = [(r, sha) for r in ([ref] if ref else ['origin/integration', 'origin/main'])
             if (sha := git('merge-base', 'HEAD', r))]
    if len(found) == 2 and git('merge-base', '--is-ancestor', found[0][1], found[1][1]) is None:
        found.pop()
    return found[-1] if found else None


def changed_files(base):
    """The paths changed since commit `base`, committed or not; None when unknown."""
    diff = git('diff', '--name-only', base)
    untracked = git('ls-files', '--others', '--exclude-standard', '--full-name')
    if diff is None or untracked is None:
        return None
    return [p for p in (diff + '\n' + untracked).splitlines() if p]


def unsafe_outside_miri(files):
    """Changed index-core library files with unsafe code that the Miri filters do not cover."""
    out = []
    for p in files:
        if any(fnmatch.fnmatch(p, d) for d in LIB) and p.endswith('.rs') and os.path.exists(p) \
                and not any(fnmatch.fnmatch(p, u) for u in UNSAFE):
            with open(p, encoding='utf-8', errors='replace') as f:
                if 'unsafe ' in f.read():
                    out.append(p)
    return out


def woken(step, files):
    if files is None:
        return True
    pats = step.wakes + EVERYTHING
    return any(fnmatch.fnmatch(p, pat) for p in files for pat in pats)


class Machine:
    """The whole machine's busy cores and memory, sampled twice a second: from /proc on
    Linux, GetSystemTimes and GlobalMemoryStatusEx on Windows; elsewhere `ok` is False and
    the gate runs one step at a time. Memory in use is total less available, so page cache
    the system could drop is not counted. Other programs' load counts too, so a gate on a
    machine that is busy with something else starts fewer steps."""

    WINDOW = 6  # samples in `busy_now`: the last three seconds

    def __init__(self):
        self.cores = os.cpu_count() or 1
        try:
            self.jiffies(), self.memory()
            self.ok = True
        except Exception:  # no /proc, no kernel32: no sensing
            self.ok = False
        self.busy = 0.0
        self.recent = collections.deque(maxlen=self.WINDOW)
        self.start = self.peak = self.memory()[0] - self.memory()[1] if self.ok else 0
        self.done = threading.Event()
        if self.ok:
            threading.Thread(target=self.sample, daemon=True).start()

    @staticmethod
    def jiffies():
        """(all time, idle time) of every core since boot, in any unit."""
        if os.name == 'nt':
            import ctypes
            idle, kernel, user = (ctypes.c_ulonglong() for _ in range(3))
            if not ctypes.windll.kernel32.GetSystemTimes(ctypes.byref(idle),
                                                         ctypes.byref(kernel),
                                                         ctypes.byref(user)):
                raise OSError('GetSystemTimes failed')
            return kernel.value + user.value, idle.value  # kernel time includes idle time
        with open('/proc/stat') as f:
            v = [int(x) for x in f.readline().split()[1:]]
        return sum(v), v[3] + v[4]

    @staticmethod
    def memory():
        """(total, available) MiB."""
        if os.name == 'nt':
            import ctypes

            class Status(ctypes.Structure):
                _fields_ = [('dwLength', ctypes.c_ulong), ('dwMemoryLoad', ctypes.c_ulong)] + \
                    [(n, ctypes.c_ulonglong) for n in (
                        'total', 'avail', 'pagefile', 'pagefile_avail', 'virtual',
                        'virtual_avail', 'extended')]
            st = Status()
            st.dwLength = ctypes.sizeof(st)
            if not ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(st)):
                raise OSError('GlobalMemoryStatusEx failed')
            return st.total >> 20, st.avail >> 20
        m = {}
        with open('/proc/meminfo') as f:
            for line in f:
                k, _, v = line.partition(':')
                m[k] = int(v.split()[0])
        return m['MemTotal'] >> 10, m.get('MemAvailable', m['MemFree']) >> 10

    def sample(self):
        last, t = self.jiffies(), time.monotonic()
        while not self.done.wait(0.5):
            try:
                now, t2 = self.jiffies(), time.monotonic()
                total, idle = now[0] - last[0], now[1] - last[1]
                if total > 0:
                    cores = self.cores * (total - idle) / total
                    self.recent.append(cores)
                    self.busy += cores * (t2 - t)
                last, t = now, t2
                total, avail = self.memory()
                self.peak = max(self.peak, total - avail)
            except Exception:
                pass

    def busy_now(self):
        """Busy cores over the last three seconds."""
        r = list(self.recent)
        return sum(r) / len(r) if r else 0.0

    def available(self):
        return self.memory()[1] if self.ok else None

    def stop(self):
        self.done.set()


def exit_code(status):
    """A wait status as Popen.returncode gives it: the exit code, or minus the signal.
    os.waitstatus_to_exitcode does this from Python 3.9 on."""
    if hasattr(os, 'waitstatus_to_exitcode'):
        return os.waitstatus_to_exitcode(status)
    return -os.WTERMSIG(status) if os.WIFSIGNALED(status) else os.WEXITSTATUS(status)


class Stop:
    """What stops the running commands when a step fails. `procs` holds each step's command
    while it runs: it is registered when it starts, and removed once it has been waited for,
    both under `lock`, so the kill neither misses a command that starts as it runs nor
    signals one that has finished. `stopped` is the steps whose command the kill signalled."""

    def __init__(self):
        self.lock = threading.Lock()
        self.procs = {}
        self.stopped = set()
        self.by = None  # the step whose failure stopped the run

    def kill_all(self, by):
        with self.lock:
            self.by = by
            for name, p in self.procs.items():
                kill(p)
                self.stopped.add(name)


def give_way(pid):
    """Lower the priority of the command `pid`, which leads its session, so that a command that
    is `first` has the cores when it wants them. Linux schedules each session as a group where
    autogroups are on, and a process's nice value then counts only within its session."""
    try:
        os.setpriority(os.PRIO_PGRP, pid, 10)
        with open(f'/proc/{pid}/autogroup', 'w') as f:
            f.write('10')
    except (AttributeError, OSError):
        pass  # Windows, no autogroups, or the command has ended


def run_cmd(step, c, out, stop, tmp):
    """Run one command with its output to `out` (None: the terminal) and its temporary files in
    `tmp`: (exit code, CPU seconds, largest process in MiB, whether the stop ended it). CPU and
    memory come from wait4 and count the command's whole process tree; where there is no
    wait4 (Windows) they are None. Once the run is stopped, a command not yet started does
    not start, and returns as stopped."""
    kw = {'start_new_session': True} if os.name != 'nt' else \
        {'creationflags': subprocess.CREATE_NEW_PROCESS_GROUP}
    e = dict(c.env if c.env is not None else os.environ)
    e.update(TMPDIR=tmp, TMP=tmp, TEMP=tmp)
    with stop.lock:
        if stop.by is not None:
            return -int(signal.SIGTERM), 0.0, 0.0, True
        p = subprocess.Popen(c.argv, env=e, cwd=step.cwd, stdout=out, stderr=subprocess.STDOUT,
                             stdin=subprocess.DEVNULL, **kw)
        stop.procs[step.name] = p
    if not c.first:
        give_way(p.pid)
    try:
        if hasattr(os, 'wait4'):
            _, status, ru = os.wait4(p.pid, 0)
            p.returncode = exit_code(status)
            cpu, rss = ru.ru_utime + ru.ru_stime, ru.ru_maxrss / 1024
        else:
            p.wait()
            cpu = rss = None
    finally:
        with stop.lock:
            stop.procs.pop(step.name, None)
            stopped = step.name in stop.stopped
    return p.returncode, cpu, rss, stopped


def marker(use, st):
    """A file in a build directory that says the step has built there and passed: until it
    exists the step's run is logged as cold, whichever step made the directory."""
    return os.path.join(use, f'.check-{st.name}')


def kill(p):
    # No p.poll() first: that would reap the process under run_cmd's wait4. A process still
    # in Stop.procs has not been waited for, so its pid (its process group's id) is its own.
    try:
        if os.name == 'nt':
            subprocess.run(['taskkill', '/T', '/F', '/PID', str(p.pid)], capture_output=True)
        else:
            os.killpg(p.pid, signal.SIGTERM)
    except OSError:
        pass


def past_walls():
    """Each step's latest logged wall time of a passing run, to start the longest steps
    first."""
    walls = {}
    try:
        with open(LOG, errors='replace') as f:
            lines = f.readlines()
    except OSError:
        return walls
    for line in lines:
        r = line.rstrip('\n').split('\t')
        # Only passing runs: a failed or stopped one ends early and would put its step last.
        if len(r) >= 7 and r[1] in TIERS and r[4] == '0':
            try:
                walls[r[2]] = float(r[3])
            except ValueError:
                pass  # one torn or hand-edited line costs only itself
    return walls


def schedule(work, tier, jobs, mem_budget, keep_going, machine, stream):
    """Run the steps of `work` as a graph: each step's commands in order, and different steps
    side by side while the machine has room. A command starts when no running command uses
    one of its build directories and, unless nothing else runs or it builds nothing (a
    command of a few seconds, such as fmt, which so reports early), when
      - the machine's busy cores over the last three seconds leave at least one of `jobs`
        idle, and SETTLE seconds have passed since the last command with a build directory
        started (a build takes a few seconds to fill the cores it will use, so the load
        must show it first);
      - fewer than `jobs` commands run;
      - the `mem` of the running commands and its own fit in `mem_budget` MiB, and the
        memory available now holds its `mem`.
    A step marked `alone` runs with nothing beside it. Side by side, the longest steps (by the
    last passing run logged, else EST) are offered the room first; with `jobs` 0 the steps run
    one at a time in the order of `work`.
    A step's output goes straight to the terminal with `stream` (one step at a time), when it
    is the only step, or when it runs `alone`; otherwise it is held and printed when the step
    fails (or always, with CHECK_VERBOSE=1). When a step fails, unless `keep_going`, the
    running commands are killed and no other command starts: a step whose command the kill
    ended, or that was between commands, is `stopped`, and one that failed on its own at the
    same moment is still reported as failed, with its output.
    Returns {name: (verdict, seconds, cold)}."""
    events = queue.Queue()
    stop = Stop()
    running = {}
    state = {st.name: {'i': 0, 'start': None, 'cpu': 0.0, 'rss': 0.0, 'cold': False,
                       'out': None, 'tmp': None, 'stream': stream or st.alone or len(work) == 1}
             for st in work}
    results = {}
    busy = set()
    if jobs <= 0:
        order = list(work)
    else:
        walls = past_walls()
        order = sorted(work, key=lambda st: -walls.get(st.name, EST.get(st.name, 0)))
    t0 = last_start = time.monotonic()

    def stamp():
        return f'[{time.monotonic() - t0:4.0f}s]'

    def admit(st, c, dirs):
        if dirs & busy:
            return False
        if not running:
            return True
        if st.alone or any(r[2].alone for r in running.values()) or jobs <= 0 or \
                not machine.ok or len(running) >= jobs:
            return False
        if not dirs:
            return True  # builds nothing: seconds long (fmt, the scripts' self-tests)
        if time.monotonic() - last_start < SETTLE or machine.busy_now() > jobs - 1:
            return False
        avail = machine.available()
        return sum(r[0].mem for r in running.values()) + c.mem <= mem_budget and \
            (avail is None or avail >= c.mem)

    def start(st, c):
        s = state[st.name]
        if s['start'] is None:
            s['start'] = time.monotonic()
            s['out'] = None if s['stream'] else tempfile.TemporaryFile('w+b')
            # A temporary folder of its own: tests that watch the folders above theirs (the
            # ingest tests watch /tmp's time) must not see another step's files come and go.
            s['tmp'] = temp_dir(f'check-{st.name}-')
            print(f'== {st.name}' if stream else
                  f'{stamp()} start {st.name}' + (', output as it comes' if s['stream'] else ''),
                  flush=True)
        s['cold'] = s['cold'] or any(not os.path.exists(marker(u, st)) for u in c.uses)
        if st.name == 'fuzz':
            for t_ in FUZZ_TARGETS:
                os.makedirs(os.path.join('fuzz', 'corpus', t_), exist_ok=True)

        def go():
            # Every way out posts an event: the loop below waits for one per running command.
            try:
                events.put((st.name, *run_cmd(st, c, s['out'], stop, s['tmp'])))
            except Exception as e:
                msg = f'check.py could not run {c.argv[0]}: {e!r}\n'
                if s['out'] is not None:
                    s['out'].write(msg.encode())
                else:
                    print(msg, end='', flush=True)
                events.put((st.name, 127, None, None, False))
        threading.Thread(target=go, daemon=True).start()

    def finish(st, code, stopped):
        s = state[st.name]
        secs = time.monotonic() - s['start']
        cold = 'cold' if s['cold'] else 'warm'
        log(tier, st.name, secs, code, s['cold'], s['cpu'], s['rss'])
        # A last command that ended well just as the kill came has passed all the same.
        verdict = 'ok' if code == 0 and s['i'] == len(st.cmds) else \
            'stopped' if stopped else f'FAILED ({code})'
        results[st.name] = (verdict, secs, s['cold'])
        shutil.rmtree(s['tmp'], ignore_errors=True)
        for u in {u for c in st.cmds for u in c.uses} if verdict == 'ok' else ():
            try:
                with open(marker(u, st), 'w'):
                    pass
            except OSError:
                pass
        use = '' if s['cpu'] is None else \
            f', {s["cpu"]:.0f} CPU-s, largest process {s["rss"]:.0f} MiB'
        if not stream:
            print(f'{stamp()} {"done" if verdict == "ok" else verdict} {st.name} in {secs:.1f}s '
                  f'({cold}{use})', flush=True)
        if s['out'] is not None:
            if verdict.startswith('FAILED') or os.environ.get('CHECK_VERBOSE'):
                s['out'].seek(0)
                print(f'---- output of {st.name}', flush=True)
                sys.stdout.buffer.write(s['out'].read())
                sys.stdout.buffer.flush()
                print(f'---- end of {st.name}', flush=True)
            s['out'].close()

    try:
        while True:
            for st in order if stop.by is None else []:
                if st.name in running or st.name in results:
                    continue
                c = st.cmds[state[st.name]['i']]
                dirs = {os.path.abspath(u) for u in c.uses}
                if admit(st, c, dirs):
                    running[st.name] = (c, dirs, st)
                    busy |= dirs
                    if dirs:  # a command with no build directory is short, or one core
                        last_start = time.monotonic()
                    start(st, c)
            if stop.by is not None:
                # A step that had started but is between commands has nothing to kill: it
                # ends here, logged and cleaned up like the others.
                for st in work:
                    if state[st.name]['start'] is not None and st.name not in running \
                            and st.name not in results:
                        finish(st, -int(signal.SIGTERM), True)
            if not running:
                break
            try:
                name, code, cpu, rss, stopped = events.get(timeout=1)
            except queue.Empty:
                continue  # look again at the machine's load
            c, dirs, st = running.pop(name)
            busy -= dirs
            s = state[name]
            s['cpu'] = None if cpu is None or s['cpu'] is None else s['cpu'] + cpu
            s['rss'] = None if rss is None or s['rss'] is None else max(s['rss'], rss)
            s['i'] += 1
            if code == 0 and s['i'] < len(st.cmds):
                continue  # its next command starts above, or the run stopped and it ends there
            finish(st, code, stopped)
            if code != 0 and not stopped and not keep_going and stop.by is None:
                stop.kill_all(name)
    except KeyboardInterrupt:
        stop.kill_all('interrupt')
        for st in work:
            s = state[st.name]
            if s['out'] is not None and not s['out'].closed:
                s['out'].close()
            if s['tmp'] is not None:
                shutil.rmtree(s['tmp'], ignore_errors=True)
        raise
    for st in work:
        results.setdefault(st.name, (f'not run: {stop.by} failed', 0.0, False))
    return results


def options(argv):
    p = argparse.ArgumentParser(description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('tier', choices=TIERS + ['list'])
    p.add_argument('--all', action='store_true', help='every step, whatever the diff touches')
    p.add_argument('--base', metavar='REF', help='what the branch is compared with')
    p.add_argument('--only', type=lambda v: set(v.split(',')), help='these steps, by name')
    p.add_argument('--keep-going', action='store_true', help='go on after a failure')
    p.add_argument('--serial', action='store_true', help='one step at a time')
    p.add_argument('--jobs', type=float, help='the cores to keep busy',
                   default=float(os.environ.get('CHECK_JOBS') or os.cpu_count() or 1))
    p.add_argument('--mem', type=float, help='the MiB the steps may use together')
    return p.parse_args(argv)


def main(argv):
    os.chdir(ROOT)
    if argv == ['--self-test']:
        missing = unchecked() + split_builds()
        print('\n'.join(missing) or 'every crate is tested and linted, and the steps share their builds')
        return 1 if missing else 0
    opt = options(argv)
    if opt.tier == 'list':
        for st in steps():
            print(f'{st.tier:5} {st.name:15} {st.about}'
                  f'{"  (skipped here: " + st.skip + ")" if st.skip else ""}')
            print(f'{"":21} wakes: {"always" if st.tier == "deep" else " ".join(st.wakes)}')
        return 0
    tier, only, keep_going, serial, jobs = \
        opt.tier, opt.only, opt.keep_going, opt.serial, opt.jobs
    if only:
        unknown = only - {st.name for st in steps()}
        if unknown:
            print(f'no such step: {", ".join(sorted(unknown))}; see `check.py list`')
            return 2
    machine = Machine()
    avail = machine.available()
    mem_budget = opt.mem or (avail * 0.8 if avail else float('inf'))
    files = None
    if not (tier == 'deep' or opt.all or only):
        base = branch_base(opt.base)
        if opt.base and not base:
            print(f'no common commit with {opt.base}: fetch it, or name another')
            return 2
        files = changed_files(base[1]) if base else None
    if files is not None:
        print(f'scoped to {len(files)} file(s) changed since the branch left {base[0]} '
              f'(--all runs every step)')
        stray = unsafe_outside_miri(files)
        if stray:
            print(f'warning: unsafe code outside the Miri filters: {", ".join(stray)}; '
                  f'add the module to MIRI_NAMES and UNSAFE in scripts/check.py')
            files = None
    upto = TIERS.index(tier)
    results, work = {}, []
    for st in steps():
        if TIERS.index(st.tier) > upto or (only and st.name not in only):
            continue
        if st.skip:
            results[st.name] = (st.name, 'skipped: ' + st.skip, 0.0)
        elif not woken(st, files):
            results[st.name] = (st.name, 'skipped: the branch changes nothing it checks', 0.0)
        else:
            results[st.name] = None
            work.append(st)
    for st in [st for st in work if st.covered_by in {other.name for other in work}]:
        results[st.name] = (st.name, f'skipped: {st.covered_by} covers it', 0.0)
        work.remove(st)
    if serial or not machine.ok:
        jobs = 0.0  # one command at a time, in step order
    if len(work) > 1:
        print(f'running {len(work)} steps ' + (
            'one at a time' if jobs <= 0 else f'side by side on {jobs:g} cores and '
            f'{mem_budget / 1024:.1f} GiB'), flush=True)
    start = time.monotonic()
    done = schedule(work, tier, jobs, mem_budget, keep_going, machine, jobs <= 0)
    for name, (verdict, secs, _) in done.items():
        results[name] = (name, verdict, secs)
    wall = time.monotonic() - start
    machine.stop()
    if work:
        failed = any(v.startswith('FAILED') for v, _, _ in done.values())
        log('check', tier, wall, 1 if failed else 0,
            any(cold for _, _, cold in done.values()),
            machine.busy if machine.ok else None, machine.peak if machine.ok else None)
    print()
    total = 0.0
    for name, verdict, secs in (r for r in results.values() if r):
        total += secs
        print(f'{name:14} {secs:7.1f}s  {verdict}')
    print(f'{"wall":14} {wall:7.1f}s  (the steps add up to {total:.1f}s)')
    if machine.ok and work:
        print(f'{"machine":14} {machine.busy:7.0f} CPU-s busy, {machine.busy / max(wall, 1e-9):.1f}'
              f' of {machine.cores} cores on average; memory in use peaked at '
              f'{machine.peak / 1024:.1f} GiB, {(machine.peak - machine.start) / 1024:+.1f} GiB'
              f' over the start')
    verdicts = [v for _, v, _ in (r for r in results.values() if r)]
    if not any(v == 'ok' for v in verdicts):
        if files is not None and not any(v.startswith(('FAILED', 'not run')) for v in verdicts):
            print(f'nothing to check: no file these steps look at has changed since {base[0]}'
                  + ('' if files else '. On integration itself, check a whole batch with '
                                      '--base origin/main, or everything with --all'))
            return 0
        print('nothing ran')
        return 1
    return 0 if all(v == 'ok' or v.startswith('skipped') for v in verdicts) else 1


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
