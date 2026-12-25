# Running the benchmarks on Linux and Windows

How to run the wall-clock and memory benchmarks (the examples under `crates/engine/examples`
and `crates/index-core/examples`) the same way on both systems: cold reads, repeats, a slow
or failing disk, and what to use to see where time went. The instruction-count gate
(`scripts/bench_gate.py`) and the ranked report (`scripts/perf_report.py`) are in
[README.md](README.md).

Related pages:

- [memory.md](memory.md): what the memory lines mean, how to find what holds memory the
  index's Budget does not count, the counting-allocator tests, the allocator and a memory cap for
  paging tests.
- [build-memory.md](build-memory.md): what each step of an index build holds, its knobs, the
  page cache it makes, and the Windows calls that matter there; `nas_store`'s build traces.
- [history.md](history.md): each run as a JSON record tagged with its machine, a history
  branch, comparing with the last runs of the same machine, the trend page, pooled
  percentiles over repeated runs.
- [windows-calibration.md](windows-calibration.md): measuring a disk with DiskSpd
  (`scripts/windows/calibrate.ps1`) and turning it into a simulated device's spec.
- [windows-tracing.md](windows-tracing.md): recording disk I/O, file I/O and hard faults
  around a benchmark with WPR, exporting to CSV, and what to look at.

## The benchmarks

| Example | What it measures | Run |
|---|---|---|
| `perf` | Build, save, open, queries, merges and memory on a synthetic tree grown from a real one; `idle` cases for the first query after a trim and the summon prefault | `perf freeze <folder> <file>`, `perf save <source> <entries> <work>`, `perf idle-save <source> <entries> <dir>`, `perf idle <dir> <case>`, `perf queries <source> <entries> <query[@sort[-]]>...` |
| `paged_bench` | Rows on disk: cold and warm first screens, counts, sorts and lists kept, typing, by pages read | `paged_bench <work>/store <ram\|disk\|auto> <limit MB> [--names ram\|compressed] [--typing-only]` |
| `tiny_bench` | The tiny profile: writing the tiny file, then cold and warm first screens through a small page cache | `tiny_bench <work>/store <word>...` |
| `space_bench` | What the disk space window asks: a folder's contents and file counts, the folders a treemap opens, files by type, the totals of a search | `space_bench <work>/store <ram\|packed\|disk\|tiny>` |
| `hdd_bench` | Hard drive mode: an opening traced read by read, with a seek model | `hdd_bench <work>/store <usual\|hard>` |
| `disk_faults` | A saved index on a disk that fails reads: every query must finish, with the pager marked damaged | `disk_faults <work>/store trace \| check <clean\|damaged>` |
| `programs` (`-p dizzy-appcore`), `read` (`-p procs`) | The list of running programs: ordering, searching and keeping it, over made-up processes; and reading those that run here | `programs [processes]`; `read` |

Build them with the `gate` profile (release without LTO, see CLAUDE.md), without the incremental
builds that its tests use and that make slower code:

```
CARGO_PROFILE_GATE_INCREMENTAL=false cargo build --profile gate -p engine --example perf --example paged_bench --example tiny_bench --example space_bench --example hdd_bench --example disk_faults
```

A 20M-entry index from a frozen tree (the frozen file keeps runs comparable; a live folder
changes under you). `perf save` saves under the identity `bench`, which the other benches open
it with, and `perf idle-save` under `perf`; `perf idle` opens either, so `perf idle work/store
<case>` works as well as a store of its own. `PERF_FLAGS=1 perf save` also keeps hidden,
read-only and system flags, made up, so that `paged_bench` and `tiny_bench` sort by marks too:

```
target/gate/examples/perf freeze C:\Windows win.src        # or /usr on Linux
target/gate/examples/perf save win.src 20000000 work        # work/store
target/gate/examples/perf idle-save win.src 20000000 work/idle
```

On an 8-core desktop with a SATA SSD a 20M store from `C:\Windows` takes about 1 GB of disk and 5 s
to save; the tiny file written from it is 3.2 GB and takes about 3 minutes.

## What the numbers mean on each system

The examples read the operating system through `testkit::bench`, so their lines mean the
same thing on both systems:

| `testkit::bench` | Linux | Windows |
|---|---|---|
| `mem().resident` | `VmRSS` | working set |
| `mem().peak` | `VmHWM`, since `reset_peak()` | peak working set, since the process started (cannot be reset) |
| `mem().anon` | `RssAnon` | private working set (the whole working set where Windows does not report it) |
| `mem().commit` | `VmData` | private bytes (commit charge) |
| `mem().faults` | minor + major faults | page faults, soft and hard together |
| `thread_names()` | `/proc/self/task/*/comm` | thread descriptions (`SetThreadDescription`, which `std` sets) |
| `drop_file_cache(path)` | `fdatasync` + `posix_fadvise(DONTNEED)` | open unbuffered and close (see below) |

Per-thread faults (`perf idle`'s `thread[...]` lines), `clear_refs` and `/proc/self/pagemap`
are Linux only; on Windows `perf idle` prints one `thread[process:0]` line with the
process's faults instead.

## Cold reads

A cold read must come from the disk, not from the operating system's file cache.

- **Linux:** `drop_file_cache` asks the kernel to drop the file's clean pages. Pages another
  process has mapped stay.
- **Windows:** the pager opens every handle it reads pages through with
  `FILE_FLAG_NO_BUFFERING` (`source.rs`), so its reads never use the file cache: clearing
  the pager (`Pager::clear`) is all a cold page read needs. Measured on a SATA SSD: a
  cold name query read 47 pages in 8-13 ms with read-ahead off, about 0.2 ms a page, the
  disk's own 4 KiB latency. Reads that do not go through the pager use
  buffered handles that the file cache serves: opening the store (`Store::open` reads each
  file whole through `Folder::read`, a plain `File::open`), the first handle a tiny file is
  opened with, and the tiny writer's sort runs. `drop_file_cache` purges those: opening a
  file unbuffered makes NTFS drop its cached pages (a 512 MiB file read at 2-4 GB/s from the
  cache, then at 410-450 MB/s just after), **but only while no other handle to the file is
  open**, this process's own included. So call it before opening the store, as `hdd_bench`
  does. During a run, with the store open, it purges nothing on Windows: the pager's reads
  are cold anyway, any other read may come from the cache. `paged_bench` and `tiny_bench`
  time queries, whose disk reads go through the pager, so their cold numbers hold.

## Repeats

One run is one sample; on one PC the trimmed first query took 4 ms in one run and 17 ms in
the next. `scripts/bench_runs.py` runs a command several times, each in a fresh process, and
prints the median of every number it printed, in the shape of one run:

```
python scripts/bench_runs.py --runs 5 --keep out/paged -- target/gate/examples/paged_bench work/store disk 450 > paged.txt
python scripts/bench_runs.py --runs 3 --range -- target/gate/examples/perf idle work/idle trim
```

- Lines are matched across runs by their text with the numbers left out, in order.
- `--range` writes `median[min..max]` for a person to read; without it the output is plain
  numbers, so `python scripts/perf_report.py compare A.txt B.txt` works on it.
- It lists on stderr the noisiest lines (a number of 1 or more that moved by over half its
  median), the ten worst first. Compare those only with care.
- `--keep DIR` saves each run; `--pause` waits between runs (default 3 s).
- `--json FILE` also saves the runs as one record for the history ([history.md](history.md));
  `--pool typing` adds percentiles over every keystroke of every run.

Not hyperfine: it times whole processes, and here the store's open would swamp the query
being measured. Not criterion or divan: they suit hot loops, while these benchmarks clear
caches between steps on purpose.

## A slower disk without one: `SIM_US`

`SIM_US=<n>` (paged_bench, tiny_bench) makes every pager read take `n` µs, reads in flight
overlapping. It is the latency-only form of `DISK_MODEL`, the simulated device with queue depth,
link bandwidth and SSD, hard drive and network share presets, in sleep or virtual time: see
[device-model.md](device-model.md). The files stay in the operating
system's cache. It delays only the pager's own reads: opening, sweeps and
anything that reads through a plain file handle run at the real disk's speed. For a disk that
is slow everywhere, use `scripts/slowdisk.sh` (Linux) or a real slow disk.

## A slow or failing disk on Linux: `scripts/slowdisk.sh`

An ext4 file system on a loop file under two device-mapper targets: dm-dust, which fails
the reads of chosen blocks, and dm-delay, which makes every read wait. Both sit below the page
cache and the file system, so caching, read-ahead and `O_DIRECT` behave as on a real slow
disk. It needs root, the `dm_dust` and `dm_delay` modules (Ubuntu:
`linux-modules-extra-$(uname -r)`), and `dmsetup`, `losetup`, `mkfs.ext4`, `filefrag` and
`python3`.

So it runs on a Linux machine or VM whose kernel has device-mapper with those two targets: a
GitHub-hosted ubuntu runner (the bench workflow's Linux job), a Linux PC, or WSL 2 with a
custom kernel built with `CONFIG_DM_DUST` and `CONFIG_DM_DELAY`. It does not run in a
container without device-mapper (no `/dev/mapper`, no modules to load).

```
sudo scripts/slowdisk.sh up /mnt/slow 4G 8        # reads wait 8 ms (about a hard drive's seek)
target/gate/examples/perf save win.src 20000000 /mnt/slow
target/gate/examples/paged_bench /mnt/slow/store disk 450
sudo scripts/slowdisk.sh delay 1                  # 1 ms: a slow network share
sudo scripts/slowdisk.sh down
```

dm-delay counts in whole milliseconds, so it models hard drives and network shares, not an
SSD's 0.1-0.2 ms; use a real SSD or `DISK_MODEL=sata-ssd` for that.

**Read errors.** `sudo scripts/slowdisk.sh bad <file> <offset> [len]` makes the device blocks
under those bytes of a file fail their reads (the blocks come from `filefrag`), and drops the
file from the cache. `clear` heals them. `faults` runs the whole test:

```
sudo scripts/slowdisk.sh faults target/gate/examples win.src 200000
```

It saves a store on a fresh disk, checks that the queries of `disk_faults` finish undamaged
(`check clean`), records the reads they make after opening (`trace`), fails the middle one,
and checks that the same queries finish with the pager marked damaged (`check damaged`). The
pager hands a page it cannot read back clamped and marks itself damaged, for the engine to
rebuild; no query may crash. A store that refuses to open with an error also passes. To check
`disk_faults` itself without a failing disk, overwrite a few bytes of a file at a traced
offset: the page then fails its checksum and `check damaged` passes the same way.

dm-dust and dm-delay need no code and leave the real page cache in place. Where the kernel
has no device-mapper, or for faults they cannot make (short reads, a
file replaced while open, a stall on one page), use the FUSE file system in
[faultfs.md](faultfs.md).

## Memory limits and paging

- `scripts/memlimit.py --limit 2G -- <command>` runs a command under a hard limit: a memory
  cgroup without swap on Linux (going over kills it), a job object's commit limit on Windows
  (an allocation over it fails). It tests that a limit holds, not how paging feels.
  With `--stat` it prints what the cgroup saw (file pages dropped and read back, faults);
  see [memory.md](memory.md#a-memory-cap-for-paging-tests) for its paging options.
- The first query after the system took the index out of memory is `perf idle`. On Linux,
  `trim` pushes the heap to swap (`MADV_PAGEOUT`, needs swap), so the faults are real disk
  reads. On Windows, `EmptyWorkingSet` only moves pages to the standby list: the faults
  after it are soft (on one PC 978 MB came back in about 210 ms, 4.6 GB/s). Making Windows
  read pages back from the pagefile takes memory pressure on the whole machine, which pages
  out other programs too. No script here does that.

## Seeing where the time went

- **Windows:** Windows Performance Recorder records page faults, disk I/O and file I/O per
  thread and per file, from an administrator prompt:
  ```
  wpr -start GeneralProfile -start DiskIO -start FileIO
  target\gate\examples\perf idle work\idle summon150
  wpr -stop idle.etl
  ```
  Open `idle.etl` in Windows Performance Analyzer (from the Microsoft Store). Disk usage and
  file I/O by process and file show what reached the disk; the memory graphs show the faults
  of each thread, which `perf idle` cannot split on Windows. A smaller profile, CSV export
  and what to compare: [windows-tracing.md](windows-tracing.md).
- **Linux:** `perf stat -e page-faults,major-faults` around a run, or `perf idle`'s own
  per-thread lines.

## The disk itself

Before comparing two machines, measure their disks with the standard tools, so the numbers
compare with published ones:

```
diskspd -b4K -r -o1 -t1 -d30 -w0 -Sh -c4G testfile.dat        # Windows: 4 KiB random reads, queue depth 1, uncached
fio --name=rr --rw=randread --bs=4k --iodepth=1 --direct=1 --size=4G --runtime=30 --time_based   # Linux
```

Raise `-o`/`--iodepth` (with `--ioengine=libaio` on Linux) to 16 or 64 for the parallel
reads of read-ahead and the summon prefault. On Windows, `scripts/windows/calibrate.ps1`
runs the whole matrix the simulated device needs (QD 1 to 64, sequential bandwidth) and
writes one JSON ([windows-calibration.md](windows-calibration.md)).

## The bench workflow (by hand only)

`.github/workflows/bench.yml` runs only when someone starts it (`workflow_dispatch`), never on
a push or a pull request. Its `jobs` input picks what runs (default `windows`):

- **Windows** (GitHub-hosted in a public repository; a self-hosted runner in a private one, where
  hosted minutes cost): the `testkit::bench` tests and the `bench_runs.py` self-test, then
  disk_faults, paged_bench, hdd_bench, tiny_bench and four `perf idle` cases on 200k entries
  from `C:\Windows\System32`, checking that memory and the warm-up thread are read.
- **Linux** (GitHub-hosted `ubuntu-latest`): the same tests, the
  read-error test (`slowdisk.sh faults`, 200k entries from `/usr`), and paged_bench (2 runs)
  and hdd_bench on a disk whose reads wait 2 ms. It needs root and the dm_dust and dm_delay
  modules, which is why it is a hosted VM. Set `linux_runner` to `self-hosted` to send it to
  a Linux machine of your own (labels `self-hosted`, `linux`) that has them and passwordless
  `sudo`.

Shared runners are too noisy for the times to mean anything, so the jobs check that the tools
work and that a failed read marks the index damaged without a crash. The outputs are uploaded
as artifacts (`bench-linux`, `bench-windows`). For numbers to compare, run the benches by hand
on a quiet machine with `bench_runs.py`.

To start it: on GitHub, Actions, **bench-tooling**, **Run workflow**, then pick the branch and
the jobs; or from a shell, `gh workflow run bench.yml --ref <branch> -f jobs=windows`.

### A self-hosted Windows runner

Only for a private copy of the repository. Anyone who can open a pull request on a public one
could run programs on the machine, so a public repository must have none registered.

The runner runs whatever the workflow file on the dispatched branch says, so its owner registers
it by hand, under a local standard user made for it: not an administrator, and not
`NT AUTHORITY\NETWORK SERVICE`. That user needs Rust through rustup, Python 3 as `python`, and Git
for Windows with `bash` and `grep -P` on its PATH. Keep `bench.yml` dispatch-only.
