# Performance and memory tooling: start here

A map of the tools that measure how fast Dizzy Spell is and how much memory it holds. Each section
says what a tool answers, the one command to try it, and which page has the rest. Times given
here were taken on a 4-core Linux virtual machine in December 2026. Commands marked **Windows
only** run nowhere else.

| Question | Tool | Page |
|---|---|---|
| What are the numbers, and what do they mean? | [results.md](results.md), which says how each was taken | [results.md](results.md) |
| How long does a search, an open or a build take? | the benchmark examples (`perf`, `paged_bench`, ...) | [benches.md](benches.md) |
| Is a difference real or noise? | `scripts/bench_runs.py` (fresh processes, medians, ranges) | [benches.md](benches.md#repeats), [below](#running-an-ab-correctly) |
| Does the window draw or work more than it should? | `scripts/window_speed.py` (gate) | [window.md](window.md) |
| Did a change cost more instructions? | `scripts/bench_gate.py` (callgrind counts, gate) | this page |
| How does it read pages on a SATA SSD, a hard drive, a share? | the simulated device, `DISK_MODEL`; `scripts/disk_gate.py` | [device-model.md](device-model.md) |
| Does a failing or stalling disk crash anything? | `faultfs` (FUSE), `scripts/slowdisk.sh` (device-mapper) | [faultfs.md](faultfs.md), [benches.md](benches.md#a-slow-or-failing-disk-on-linux-scriptsslowdisksh) |
| What does each memory line mean, and who holds the gap? | `testkit::bench::mem`/`heap`, heaptrack, the counting allocator | [memory.md](memory.md) |
| What does a build hold at each step? | `nas_store`, `perf first-index`, `RSS_TRACE` | [build-memory.md](build-memory.md) |
| Does it stay under a memory cap? | `scripts/memlimit.py` | [memory.md](memory.md#a-memory-cap-for-paging-tests) |
| Did this run move against the last ones on this machine? | `scripts/bench_history.py` | [history.md](history.md) |
| Where did the time go on Windows? | DiskSpd (`calibrate.ps1`), WPR and WPA | [windows-calibration.md](windows-calibration.md), [windows-tracing.md](windows-tracing.md) |
| How close is a walk or a restart to the least time it can take? | `floorwalk`, `vs_plocate` (`PROFILE`, `SPEED`) | [floors.md](floors.md) |
| What takes the most time and memory, ranked? | `scripts/perf_report.py`, `perf core` | [below](#ranked-hotspots) |
| What does a search inside files cost? | the `search` example of `dizzy-content` | [content.md](content.md) |

How long you wait on builds and tests, and which check tier to run when, is in `CLAUDE.md`
("What to run when"); what each check guarantees is in
[../verification/harness.md](../verification/harness.md).

## Which check step uses which tool

`python3 scripts/check.py list` prints every step, its tier and the paths that wake it. The
ones that measure performance or memory:

| Tier | Step | Tool | What fails it |
|---|---|---|---|
| fast | `test-debug` | `scripts/ptest.py`, with the `alloc_budget` tests at 100k entries (`testkit::scaled`) | a query or merge allocating over its budget, or holding memory after it returns |
| fast | `testkit` | `cargo test -p testkit` (the counting allocator, `testkit::bench`) | the measuring tools themselves |
| fast | `bench-runs` | `bench_runs.py --self-test` | a wrong median or line match |
| fast | `bench-history` | `bench_history.py --self-test`, `disk_calibrate.py --self-test` | a wrong record parse, noise rule or DiskSpd conversion |
| fast | `third-party` | `third_party.py --self-test` | the release's licence notices naming a text twice or missing a licence file |
| gate | `test-release` | `ptest.py --profile gate --memlimit 1G` (`memlimit.py` around each test binary); `alloc_budget` at 1M | any test process going over 1 GiB; the budgets at 1M |
| gate | `memory` | `memlimit.py --limit 320M -- perf memory . 1000000 --tolerance 0.15` | the index's count of its own memory more than 15% from what the process holds |
| gate | `faultfs` | `crates/faultfs` tests with `FAULTFS_REQUIRE=1` (Linux with `/dev/fuse`) | a query that crashes or a pager not marked damaged on a bad read |
| gate | `windows` | clippy of the core crates, the command line and testkit for `x86_64-pc-windows-gnu` | the benches' Windows memory and cache code not compiling |
| gate | `window` | `scripts/window_speed.py` (needs Xvfb and xdotool) | frames, messages and views of a scripted session over `bench/window_baseline.json` |
| gate | `bench` | `scripts/bench_gate.py` (needs valgrind) | instruction counts over `bench/baseline.json` |
| gate | `disk` | `scripts/disk_gate.py` | pages, wasted read-ahead, reads or modeled time over `bench/disk_baseline.json` |
| deep | `perf` | `perf_report.py run 1000000` | nothing: it saves a record and prints what moved |

Fast and gate steps run only when the branch touches what they watch, counted from where it
left `integration` (or `main`), so a docs-only branch runs only the spelling check. Nothing in any tier pushes
a bench record or runs a wall-clock comparison that can fail: those are explicit commands.

## First run: a small store and one benchmark

Build the examples in the `gate` profile (release without LTO), give the worktree its own
target directory, and turn incremental builds off: they are for the gate's tests, and inline less
(up to 24% more instructions). The numbers in these documents were measured without them.

```
export CARGO_TARGET_DIR=$PWD/target CARGO_PROFILE_GATE_INCREMENTAL=false
cargo build --profile gate -p engine --example perf --example paged_bench --example tiny_bench --example hdd_bench --example disk_faults
mkdir -p work                                                 # freeze does not make its folder
target/gate/examples/perf freeze /usr work/usr.src            # a frozen tree: runs stay comparable
target/gate/examples/perf save work/usr.src 200000 work       # a store of 200k entries in work/store
target/gate/examples/paged_bench work/store disk 64           # rows on disk, a 64 MB limit
```

`paged_bench` prints one `name<TAB>value<TAB>unit` line per measurement and a row per query
(cold and warm first screens, counts, pages read, read-ahead, `wasted`), then the memory
lines. The 200k store is 7 MB and `paged_bench` runs in about 2 s (it idles `IDLE_MS`, 2000 ms, before
its last memory lines). Stores for memory work are 2M and 20M entries; a 20M store is 0.7-1 GB.

## The benchmark examples

`crates/engine/examples`, `crates/index-core/examples` and `crates/ingest/examples`. The engine's
measure what a person waits for; index-core's measure one layer (a build, a merge, the names) and
the gates; ingest's measure reading the disk and following its changes.

| Example | Measures | Page |
|---|---|---|
| `perf` | `freeze`, `save`, `core` (build, save, open, queries, merges at N entries), `memory` (the memory gate), `idle`/`idle-save` (the first query after a trim), `merge` (a merge in the writer thread, with a reader), `crawl`, `materialize` + `first-index` (the Auto bound), `similar` | [benches.md](benches.md), [build-memory.md](build-memory.md) |
| `paged_bench` | rows on disk: cold and warm screens, counts, sorts, typing; `ONLY=<query>`, `--typing-only`, `READ_AHEAD=0`, `IDLE_MS`, `MALLOC_TRIM=1`, `TRACE_OUT` | [benches.md](benches.md), [device-model.md](device-model.md) |
| `tiny_bench`, `hdd_bench` | the tiny profile through a small cache; hard drive mode with a seek model | [benches.md](benches.md) |
| `disk_faults` | every query finishes on a store whose reads fail | [benches.md](benches.md#a-slow-or-failing-disk-on-linux-scriptsslowdisksh) |
| `nas_store` (index-core) | a 20M build under a 1 GiB limit, step by step, with `RSS_TRACE` | [build-memory.md](build-memory.md) |
| `disk_gate`, `disk_replay` (index-core) | the disk gate; a read trace through any device spec | [device-model.md](device-model.md) |
| `gate_bench` (index-core) | the instruction-count scenarios | this page |
| `soak` (ingest) | whether following changes for long holds more and more memory: trees made and deleted all day, a watcher that waits, CPU time for each event | [memory.md](memory.md#following-changes-for-long) |

The benches read memory and the cache through `testkit::bench` (`mem()`, `heap()`,
`drop_file_cache`, `trim()`), which means the same on Linux and Windows: the table is in
[benches.md](benches.md#what-the-numbers-mean-on-each-system), and what each memory line
counts in [memory.md](memory.md#the-numbers).

**Allocator settings.** The app calls `engine::tune_allocator` first thing (glibc: a fixed 1
MiB mmap threshold, four arenas, and an idle trim thread; nothing on Windows). Most benches do
the same: `paged_bench`, `tiny_bench`, `hdd_bench` and `perf`'s `crawl`, `memory` and
`first-index` cases call `engine::tune_allocator`, and index-core's `nas_store`, which cannot
reach the engine, calls `testkit::bench::tune_like_app()`, as does `merge_bench`. The other
`perf` cases (`core`, `save`, `idle`) and index-core's other examples run on glibc's defaults.
`BENCH_MALLOC=default` keeps glibc's own settings in `paged_bench`, `perf crawl`, `perf memory`,
`nas_store` and `merge_bench` (and starts no idle trim), to compare; `GLIBC_TUNABLES` wins over
either. Both arms of an A/B must
run with the same settings, or the allocator, not the change, is what you measure: at 20M
glibc's defaults hold about 200 MB more at a build's peak
([build-memory.md](build-memory.md#the-allocator-already-tuned-in-the-app-not-in-the-benches)).

## Repeats: `scripts/bench_runs.py`

One run is one sample; on a shared machine two identical runs differ by up to half on steps
under 30 ms. `bench_runs.py` runs a command several times, each in a fresh process, and prints the
median of every number in the shape of one run:

```
python3 scripts/bench_runs.py --runs 3 --range -- target/gate/examples/paged_bench work/store disk 64
python3 scripts/bench_runs.py --range --merge ab/a-*.txt          # runs saved by a loop (below)
```

`--range` writes `median[min..max]`; without it the output is plain numbers for
`perf_report.py compare A.txt B.txt`. `--keep DIR` saves each run, `--pause S` waits between
runs (default 3 s), `--json FILE` writes a history record, `--pool typing` pools every
keystroke's time. The noisiest lines are listed on stderr. Details:
[benches.md](benches.md#repeats).

## Running an A/B correctly

A machine is noisy and its disk cache carries over from run to run, so an A/B that runs all of A
and then all of B measures the drift as much as the change. The rules that held up:

1. **Two binaries, built once each**, in their own target directories (a worktree per arm, or
   copy the binary out after each build). Same profile (`gate`), same features, same allocator
   settings (above).
2. **Alternate in fresh processes, and swap the order every round** (A B, B A, A B, ...). In a
   back-to-back 20M A/B the second arm paid the first run's ~3 GB of dirty-page writeback;
   swapping the order spreads that over both arms.
3. **`sync` before each run**, so writes left by the run before land before the timer starts.
4. **One large run at a time.** A 20M run holds 0.5-3 GB and a core or more. Develop at 2M or
   less.
5. **Medians with ranges, and a gain only when the ranges do not overlap.** Three rounds is
   the least; five when the ranges touch.

A loop that does all of it (here at 200k):

```
mkdir -p ab
cp target/gate/examples/paged_bench ab/paged_bench-a      # built on the base
# ... check out or build the change, then:
cp target/gate/examples/paged_bench ab/paged_bench-b
for i in 1 2 3 4; do
  if [ $((i % 2)) -eq 1 ]; then order="a b"; else order="b a"; fi
  for arm in $order; do
    sync
    ab/paged_bench-$arm work/store disk 64 > ab/$arm-$i.txt
  done
done
python3 scripts/bench_runs.py --range --merge ab/a-*.txt > ab/a.txt
python3 scripts/bench_runs.py --range --merge ab/b-*.txt > ab/b.txt
paste ab/a.txt ab/b.txt | grep -E '^mem\.(open|queries|idle|trimmed)\.rss'
```

`perf_report.py compare` reads only plain numbers: merge without `--range` for it, and note
that it hides every change under 50%, memory lines included. For memory and counts read the ranged
files side by side.

**Windows only.** There is no `sync` in PowerShell; alternate the order and keep a pause
between runs. The loop shape is the one in
[memory.md](memory.md#windows) (runs written with `Set-Content -Encoding ascii`, merged with
`bench_runs.py --merge`).

## Instruction counts: `scripts/bench_gate.py`

`gate_bench` runs fixed scenarios (build, names, rows, changes, merge, counts) under
callgrind, counting only inside the measured function, and compares with
`bench/baseline.json`. Counts do not move with machine load, so a small threshold means
something; they do move with the compiler and CPU features, which the baseline records.

```
python3 scripts/bench_gate.py                 # compare; exit 1 on a regression
python3 scripts/bench_gate.py --json run.json # also a history record
python3 scripts/bench_gate.py --update        # only when a change is meant to move them
```

Needs valgrind. It cannot see memory bandwidth, cache misses or threads waking: those need
the wall-clock examples.

## The simulated device: `DISK_MODEL`

The pager can send every read through a model of a disk (`crates/index-core/src/device.rs`):
command slots, a service time, one shared link, seeks for a hard drive. Presets `sata-ssd`
(a Kingston SUV500, measured), `nvme`, `hdd` and `nas`; `,virtual` adds up modeled time instead
of sleeping, so numbers do not move with load.

```
DISK_MODEL=sata-ssd,virtual target/gate/examples/paged_bench work/store disk 64 --names ram
DISK_MODEL=hdd,virtual READ_AHEAD=0 target/gate/examples/paged_bench work/store disk 64
TRACE_OUT=work/reads.tsv target/gate/examples/paged_bench work/store disk 64
target/gate/examples/disk_replay work/reads.tsv sata-ssd hdd       # what those reads cost on each
python3 scripts/disk_gate.py                                        # the gate: 28 queries, two models
```

`paged_bench` then prints a `<class>.reads` line per query (reads, pages, most in flight,
modeled ms) and `device.model_ms`. `SIM_US=<n>` is the old latency-only form. The presets,
the counters (`wasted` is read-ahead that cost a read and saved none) and recalibrating from a
DiskSpd run: [device-model.md](device-model.md).

## A failing or slow disk: faultfs and slowdisk.sh

`crates/faultfs` (Linux only, needs `/dev/fuse` and root or `fusermount3`) passes a folder
through FUSE and makes chosen reads fail, come back short or flipped, stall, or come from
another file, by rules per file and byte range; `--device sata-ssd` puts the SSD's
model under every read, not only the pager's.

```
cargo build --profile gate -p faultfs --bin faultfs
mkdir -p /mnt/faulty
target/gate/faultfs mount work /mnt/faulty --rule 'seg-*@8k+4k eio'     # stays in the foreground
target/gate/examples/disk_faults /mnt/faulty/store check damaged        # from another shell
FAULTFS_REQUIRE=1 python3 scripts/ptest.py -p faultfs                   # the gate's tests
```

Tests mount with `faultfs::mount_for_test`, which skips where FUSE is missing unless
`FAULTFS_REQUIRE=1`. Rules, options and the tests: [faultfs.md](faultfs.md).
`scripts/slowdisk.sh` does the same at the block layer with dm-dust and dm-delay; it needs
device-mapper, so it is for a Linux PC or VM, not a container ([benches.md](benches.md#a-slow-or-failing-disk-on-linux-scriptsslowdisksh)).

## Memory: the numbers, the gap, and budgets

[memory.md](memory.md) is the long page. In short:

- **The lines.** `rss`, `rss_anon`, `commit` from the operating system; `heap.in_use`,
  `heap.free` (freed and kept by the allocator: resident, counted by no budget),
  `heap.arenas` from the allocator; `budget.<tag>` from the index's own `Budget`. A gap
  between `rss` and the Budget is retention (trim and see), scratch in flight, or memory
  nobody frees ([memory.md](memory.md#attributing-a-gap-between-rss-and-the-budget)).
- **Which code allocates it:** heaptrack on a 2M store
  ([memory.md](memory.md#which-code-allocates-it-heaptrack)). On Windows, WPR's heap profile.
- **The counting allocator** (`testkit::alloc::Counting`) is a global allocator with
  counters of bytes held, the peak, allocations and bytes allocated; `measure(f)` says what
  `f` allocated at its peak and what it left. Each crate keeps its tests in one file of its own
  so the counters are that process's alone:
  `crates/engine/tests/alloc_budget.rs` (every query as the window runs it, in RAM and from a
  cold disk cache; rows at a few allocations each) and
  `crates/index-core/tests/alloc_budget.rs` (a 1% merge, `Snapshot::write_path`). They state a
  budget per entry plus a fixed part, and that a query holds nothing once it returns. When one
  fails, ask whether the new scratch is needed and whether it should be charged to the Budget
  ([memory.md](memory.md#counting-allocator-tests), [memory.md](memory.md#rules-for-new-code)).
- **Allocator A/Bs.** `--features mimalloc` (or `jemalloc`, benches only, one at a time, in a
  target directory of its own) swaps the global allocator of the examples;
  [memory.md](memory.md#the-allocator) has the results and the knobs.

### `scripts/memlimit.py`

Runs one command under an operating-system cap: a memory cgroup without swap on Linux (going
over kills it, exit 137), a job object's commit limit on Windows (an allocation over it
fails). It is the gate's oracle around every test binary and the `memory` step, and a paging
test by hand:

```
python3 scripts/memlimit.py --limit 320M -- target/gate/examples/perf memory . 1000000 --tolerance 0.15   # the gate's memory step
python3 scripts/memlimit.py --limit 650M --stat -- target/gate/examples/paged_bench work/store auto 450  # peak, refaults, faults on stderr
```

`--stat` prints the cgroup's peak and file and anonymous pages, refaults and major faults:
under a cap the kernel drops the command's file pages first, so later reads are real disk
reads. `--swap` allows swap where there is some; `--high` needs cgroup v2. **Windows only:** `--working-set` caps the working set instead, a soft-fault
test (pages go to the standby list, not the pagefile).
[memory.md](memory.md#a-memory-cap-for-paging-tests).

### Build memory

`nas_store` builds a NAS-like 20M index under a 1 GiB limit and, with `RSS_TRACE=<file>` and
`DIZZY_PHASES=trace`, traces resident, anonymous, heap and cgroup memory through each step;
`perf materialize` + `perf first-index` (with `ROOM_MB` to pretend less memory) checks the
Auto bound. Both are in [build-memory.md](build-memory.md), with the knobs (`SPILL_OVER`, the
build grant, `SPILL_DIR`) and what the page cache and Windows do with a build's spill.

## Bench history

Wall-clock numbers mean something only against earlier runs of the same machine.
`bench_runs.py --json`, `bench_gate.py --json` and `perf_report.py run` write one JSON record
tagged with the machine id (`DIZZY_MACHINE`, for example `cloud-4c` or
`win11-sata`), commit, OS and compiler:

```
DIZZY_MACHINE=cloud-4c python3 scripts/bench_runs.py --runs 3 --json work/paged.json -- target/gate/examples/paged_bench work/store disk 64 > /dev/null
python3 scripts/bench_history.py compare work/paged.json        # against the last runs of cloud-4c
python3 scripts/bench_history.py trend --out work/trend.html     # an HTML page of charts (--local adds .timings/perf/)
python3 scripts/bench_history.py save work/paged.json            # commits to the bench-history branch and pushes
```

`compare` flags a metric only when it leaves the earlier runs' range by more than their
noise, and judges nothing with fewer than three earlier runs. `save` is always explicit; no
check tier pushes. Counts are the trustworthy signal on a shared machine; judge times on a quiet
one. [history.md](history.md).

## Ranked hotspots

`python3 scripts/perf_report.py run 1000000` builds `perf` in release, runs `perf core` on a
tree frozen from `/` at 1M entries, saves `.timings/perf/<sha>-1000000.tsv` and a record, and
compares with the last run of the same size (`compare A.tsv B.tsv`, `hot A.tsv` by hand). It is
the deep tier's `perf` step. `PERF_SOURCE=<folder or .src>` walks another tree. `perf similar` and
`perf search-cost` time the passes behind similar names and patterns.

## Wait time

`scripts/check.py` and `scripts/ptest.py` log every step's wall time to `.timings/waits.tsv`;
`scripts/timed.sh <label> <command...>` logs anything else, and
`python3 scripts/waits.py --since 1d` prints the totals and the slowest steps. Put its output
in a pull request that is about build or test speed.

## The Windows session

**Windows only.** Run these in Developer
PowerShell (MSVC on the path), from the repository's root. Everything a session writes goes to
a temporary folder: point **both** `APPDATA` and `LOCALAPPDATA` at it (the settings live under
the first, the saved index and usage history under the second), or, for the app alone, set
`DIZZY_NO_SAVE=1`, which keeps the saved index and usage history out (it still reads the
settings under `APPDATA`). The benches take their store paths on the command line.

1. **Calibrate the disk once** (DiskSpd 2.x from Microsoft's releases, no administrator
   prompt, about 6 minutes, the PC left alone), then turn the JSON into a `DISK_MODEL` spec:
   ```
   $env:DIZZY_MACHINE = "win11-sata"
   powershell -ExecutionPolicy Bypass -File scripts\windows\calibrate.ps1 -Drive C: -DiskSpd C:\tools\diskspd\amd64\diskspd.exe
   python scripts\disk_calibrate.py calibrate-win11-sata-C-<time>.json
   ```
   [windows-calibration.md](windows-calibration.md) has the details.
2. **Run the benches sandboxed**, with repeats and a history record:
   ```
   $w = "$env:TEMP\dizzy-perf"
   $env:APPDATA = "$w\appdata"; $env:LOCALAPPDATA = "$w\localappdata"
   New-Item -ItemType Directory -Force $env:APPDATA, $env:LOCALAPPDATA | Out-Null
   $env:DIZZY_MACHINE = "win11-sata"
   $env:CARGO_TARGET_DIR = "$w\target"
   $env:CARGO_PROFILE_GATE_INCREMENTAL="false"
   cargo build --profile gate -p engine --example perf --example paged_bench
   $ex = "$env:CARGO_TARGET_DIR\gate\examples"
   & "$ex\perf.exe" freeze C:\Windows "$w\win.src"
   & "$ex\perf.exe" save "$w\win.src" 2000000 "$w\work"
   python scripts\bench_runs.py --runs 5 --range --json paged.json -- "$ex\paged_bench.exe" "$w\work\store" disk 450 | Set-Content -Encoding ascii paged.txt
   python scripts\bench_history.py save paged.json
   ```
   `Set-Content -Encoding ascii` because Windows PowerShell's `>` writes UTF-16, which the
   scripts read only through `--merge`. The memory lines mean the working set (`rss`), private
   bytes (`commit`, Task Manager's number) and the process heap's `HeapSummary` (`heap.*`).
3. **Trace what reached the disk** with WPR around one step (`ONLY=<query>` runs one
   `paged_bench` query). Recording needs an administrator prompt; the benchmark runs in the
   session above while it records:
   ```
   wpr -start scripts\windows\dizzy-io.wprp!DizzyIO -filemode                 # administrator prompt
   $env:ONLY = "size:>10mb"; & "$ex\paged_bench.exe" "$w\work\store" disk 450; Remove-Item Env:ONLY
   wpr -stop paged-size10mb.etl "paged_bench size:>10mb, disk 450"         # administrator prompt
   ```
   Read it in WPA or export it as CSV: [windows-tracing.md](windows-tracing.md) says which
   table answers which question.
4. **The app itself**, in the same session (so `APPDATA` and `LOCALAPPDATA` still point at
   `$w`): `$env:DIZZY_NO_SAVE = "1"; cargo run --release -p dizzy-ui -- <folder>`. Your own
   index, history and settings are neither read nor changed.
5. **Clean up:** `Remove-Item -Recurse -Force $w` (the store, the build and the sandboxed
   folders), keeping `paged.txt`, `paged.json` and the `.etl`.

Give each machine and disk a machine id of its own, and never compare across them.
