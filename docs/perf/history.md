# Bench history

Wall-clock numbers mean something only against earlier runs of the same machine. Each run can be
saved as one JSON record tagged with the machine it ran on, the records go to a git branch, and a
run is compared with the last runs of the same machine.

| Script | What it does |
|---|---|
| `scripts/bench_record.py` | The record: what is in it, the machine id, reading a benchmark's text (used by the others) |
| `scripts/perf_report.py run` | Saves `.timings/perf/<id>.json` beside its TSV (the deep tier's `perf` step) |
| `scripts/bench_gate.py --json FILE` | The instruction counts as a record |
| `scripts/bench_runs.py --json FILE` | The median of several runs of any benchmark as a record, with each number's range |
| `scripts/bench_history.py` | `save` to the history branch, `compare` with earlier runs, `trend` page, `list` |

Nothing in the fast or gate tier saves or pushes a record. The deep tier's `perf` step
writes its record locally; saving it to the branch is always an explicit command.

## Machine ids

Runs are compared only with runs of the same machine id, never across ids: two machines differ by
more than any change measured on one of them.

- `DIZZY_MACHINE` sets it. Use a name that says what the numbers depend on, for example
  `cloud-4c` (a 4-core virtual machine), `win11-sata` (a Windows 11 PC with the index on its SATA
  SSD) or `win11-hdd`.
- Without it the id is `<os>-<cpus>c-<6 hex digits of the host name's SHA-1>`, for example
  `linux-4c-f1d2e3`. That keeps two machines apart, but a renamed host starts a new history,
  and so does every new virtual machine. Set `DIZZY_MACHINE` wherever runs are meant to line up.
  Such an id is good for local records only: `save` refuses it (see "What it publishes" below).
- One machine with two disks is two ids when the disk matters (the store's disk is not
  detected).

## The record

```
{"schema": 1, "id": "20261205T200359Z-6a8b80d-perf-core-1000000",
 "kind": "perf-core", "suite": "perf core 1000000",
 "commit": "6a8b80db00...", "commit_short": "6a8b80d", "dirty": true, "branch": "...",
 "utc": "2026-12-05T20:03:59Z", "machine": "cloud-4c", "machine_source": "DIZZY_MACHINE",
 "os": "Linux-6.18.44-...-x86_64-with-glibc2.39", "cpus": 4, "cpu": "Intel(R) Xeon(R) ...",
 "rustc": "rustc 1.100.1 (20ddd0171 2026-11-25)", "profile": "release",
 "command": ["target/release/examples/perf", "core", ".timings/perf/source.src", "1000000"],
 "runs": 1,
 "scenarios": {"build.time": {"ms": 582.2}, "mem.run_peak": {"mb": 200.9},
               "process": {"wall_ms": 7662.8, "peak_mb": 115.8}, ...},
 "ranges": {"name config": {"cold_ms": [1.78, 9.05]}, ...}}
```

`suite` names what ran; only runs with the same machine id, suite and profile are compared.
For `bench_runs.py` it is the program and its arguments that are not paths
(`paged_bench disk 64`), or `--suite NAME`. `profile` comes from the binary's path
(`target/gate/...`), or `--profile`. `ranges` (several runs only) is each number's min and
max over the runs.

### How a benchmark's text becomes scenarios

The benchmarks print text, not JSON, so the record reads that text (`bench_record.parse_text`)
and keeps the benchmark's own names:

| Line | Scenario | Metrics |
|---|---|---|
| `build.time	582.228	ms` (perf core) | `build.time` | `ms` (named by the unit; `mb` for MB) |
| `open_ms	80.0` | `open_ms` | `value` |
| a header `class	query	cold_ms	pages	...` then `name	config	5.11	47	...` | `name config` | `cold_ms`, `pages`, `wasted`, ... |
| a header `class.reads	query	reads	...` then `name.reads	config	12	...` | `name config` (joined) | `reads`, `read_pages`, `model_cold_ms`, ... |
| `typing.paint	p50 2.71	p95 8.46	max 9.10	...` | `typing.paint` | `p50`, `p95`, `max` |
| `pager	PagerStats { hits: 10, misses: 2, wasted: 0 }` | `pager` | `hits`, `misses`, `wasted`, ... |
| `pager.reads	120	0.5 MB	max in flight 4` | `pager.reads` | `value`, `mb`, `max_in_flight` |

A row under a header must have a number in every column except the first and the naming ones
(`class`, `query`, `word`, `len`, `what`), so other lines with as many fields are not taken for
rows. A scenario printed twice gets `#2` on the second. Lines with no number are skipped.
So `paged_bench` gives per query the wall ms (`cold_ms`, `count_ms`, `warm_ms`), pages read
(`pages`, `count_pages`), read-ahead and `wasted`, and with the device model the reads
issued and the modeled ms; `bench_gate.py` gives `instructions` per scenario; `perf core` its
times and memory lines.

The runner adds the scenario `process`: `wall_ms`, the whole process, and `peak_mb`, its peak
resident memory as the operating system reports it to the parent (`ru_maxrss` on Linux, the
peak working set on Windows). A process that resets its own peak lowers this number on Linux
(`perf` does, through `/proc/self/clear_refs`: `process.peak_mb` 115.8 against its own
`mem.run_peak` 200.9), so read a benchmark's own peak line where it prints one.

## Saving: `bench_history.py save`

```
DIZZY_MACHINE=cloud-4c python scripts/perf_report.py run 1000000
python scripts/bench_history.py save .timings/perf/<id>.json
```

It commits the record as `runs/<machine>/<id>.json` on the branch `claude/bench-history`
and pushes it to `origin`. The branch holds only `runs/` and a README, never code, and is
never merged.

- **The branch** is `claude/bench-history`, a name the maintainers' coding agents may push to.
  `--branch` picks another, `--remote` another remote.
- **How:** plain git plumbing with a private index file (`hash-object`, `update-index`,
  `write-tree`, `commit-tree`, `push`), so it needs no checkout of the branch and no worktree,
  leaves the working tree and the current branch alone, and works the same in Git for
  Windows.
- **What it publishes:** anyone who can read the repository can read the branch. So the record goes
  without its `command`, whose arguments name folders; the commit's author is `bench-history`, not
  your `user.name`; and a machine id made from the host name is refused, because guesses can be
  checked against it. Name the machine with `DIZZY_MACHINE` at the run or `--machine` at the save.
  The rest goes as it is, with the suite and scenario names, which can hold the queries you typed
  and what the benchmark printed. Don't save a run that prints your own file names
  (`search ... --show`).
- **Races:** it fetches the branch first and commits on top of it. A push that is rejected
  because someone pushed first is fetched and built again, up to 4 times; it never forces.
- **Offline:** `--no-push` commits to the local branch only; the next `save` that pushes
  carries those runs too (the new commit joins both sides' runs).
- `--repo DIR` runs git in another clone.

## Comparing: `bench_history.py compare`

```
python scripts/bench_history.py compare [RUN.json] [--k 10] [--local] [--fail] [--all]
```

RUN (default: the newest record in `.timings/perf/`) against the last K (10) runs before it
with the same machine id, suite and profile, from the branch (the remote's, fetched, joined
with the local branch's, which holds the `--no-push` saves) and, with `--local`, from
`.timings/perf/`.

A metric **moved** when it is outside the earlier runs' range **and** further from their
median than the noise: the largest of 3 x 1.4826 x their median absolute deviation (about 3
standard deviations for normal noise), a share of the median, and a floor. The share is 5%
(`--rel`) for counts, memory and modeled times, and 50% (`--rel-time`) for wall-clock times
(`*_ms`, `*_us`, `p50`/`p95`/`max`), the same allowance as `perf_report.py compare`: on a
shared 4-core machine two runs differ by up to half on steps under 30 ms. The floor is 0.5, or
1 ms for wall-clock times. With fewer than 3 earlier runs everything is printed and nothing
is judged. When the compiler differs between the runs a note says so. Exit 0; with `--fail`,
1 when something moved.

Checked with four records of one build and a fifth with `READ_AHEAD=0`: the same build moved 6 of 365
metrics, all wall-clock times of cold queries under 10 ms, and no count; without read-ahead 46 moved,
every one of the counts it should. Resident memory moves by up to a quarter between identical runs
on a shared machine, so the 5% share flags it too. Counts are the trustworthy signal; judge timings
and resident memory on a quiet machine or with more runs.

## The trend page: `bench_history.py trend`

```
python scripts/bench_history.py trend [--machine M] [--suite S] [--metric REGEX] [--max 60] [--out FILE]
```

One static HTML file (default `.timings/perf/trend.html`), no scripts and nothing downloaded:
a section per machine id, suite and profile, and in it a small inline-SVG chart per metric,
oldest run on the left, with the noise band of the earlier runs and the latest point marked.
The metrics that moved most in the latest run come first, the rest up to `--max` by name;
`--metric 'pages|wasted|model'` picks some. Hover a point for its commit and time. The page can be opened from disk.

## On Windows

```
set DIZZY_MACHINE=win11-sata
python scripts\bench_runs.py --runs 5 --pool typing --json paged.json -- target\gate\examples\paged_bench.exe work\store disk 450
python scripts\bench_history.py save paged.json
python scripts\bench_history.py compare paged.json
```

The disk under the store is part of what is measured: calibrate it once
([windows-calibration.md](windows-calibration.md)) and keep one machine id per disk.

## Pooled percentiles

`paged_bench` prints `typing.paint` with p50, p95 and max over one pass (99 keystrokes), so
its max is one sample. `bench_runs.py --pool typing` pools every keystroke of every run and
prints `typing.pooled` with p50, p95, p99 and max by nearest rank (the smallest sample with
at least that share of samples at or below it). Three runs on the 1M store: one pass's
`p95 7.79 max 15.00` (median of three), pooled `p95 7.26 p99 14.53 max 21.27` over 297
samples.
