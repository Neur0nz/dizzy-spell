# The simulated device

The benchmarks and some tests read the index's pages through a model of a disk instead of
the machine's own, so that a machine with a fast disk and a full page cache can say how long
the reads would take on a SATA SSD, a hard drive or a network share. The model is
`crates/index-core/src/device.rs`; the pager sends every read through it when one is set
(`Pager::set_device`).

`SIM_US`, its latency-only form, lets every reading thread sleep on its own, so 32 I/O workers behave
as 32 disks and read-ahead never slows anyone else's reads. A read-ahead bug that was 3-9x slower on
a real SATA SSD at a 1 MB cache did not show there; the full model shows it.

## What it models

One device per pager, shared by every file handle, demand read, sweep and I/O worker:

- **Command slots** (`qd`): how many reads it serves at once. A read takes the slot that frees
  first and starts when it arrives or when that slot frees.
- **Service time** (`lat_us`): each command's time before its transfer. A read that starts
  where one of the last 8 reads ended in the same file (a sequential stream) takes
  `seq_lat_us` instead, when set: an SSD reads ahead within a stream on its own.
- **One link** (`mbps`): every transfer passes through it, one after another, taking
  `bytes / bandwidth`. The slot is held until its transfer ends.
- **Seek** (hard drives, `seek_min_us`, `seek_max_us`, `rot_us`, `span_gb`, `gap_mb`): a read
  that does not start where the last one ended adds `min + (max - min) * sqrt(distance /
  span)` and half a turn. Files are taken to lie `gap_mb` apart, since the model does not know
  where they are on the platter.

Reads are served in the order they reach the model (first come, first served).

### Two modes

- **Sleep** (the default): the reading thread sleeps until its read's modeled completion, so
  wall times look like the device's. `std::thread::sleep` overshoots by 50-100 us on Linux,
  which a 35 us stream read cannot show; prefer virtual time below about 200 us.
- **Virtual** (`,virtual`): nothing sleeps. Each thread keeps a clock. A demand read arrives
  at its thread's clock and moves the clock to its completion; a read-ahead is placed on the
  device when it starts, at the starting thread's clock, and waiting for it moves the clock to
  its last completion. In this mode the pager also runs read-ahead on the thread that starts
  it, so which pages are cached does not hang on how the workers were scheduled
  (`max_in_flight` then counts only a query's lanes reading on demand). CPU time is not modeled: the clock moves only by waiting on the
  device. `PagerStats::device_ns` is the latest completion, the time the device would have
  taken for everything read so far.

**Determinism.** For a fixed sequence of requests from one thread the modeled time is the
same on every run. A query whose parallel lanes read on demand (Tiny's walks, the row side's
lanes over segments) gives each thread its own clock, starting at the latest completion any
thread had waited for when it first reads (after `Device::settle`, which benches call between
queries); the threads share the slots and the link, so the result depends on the order their
reads reach the model, which can change from run to run. On the hard drive model each change
of order is a seek: a walk reading on demand from more than one lane measured 0.2-6 s across runs, the
same walk with read-ahead 66 ms every time.

## Presets

| preset | slots | service | stream | link | seek | from |
|---|---|---|---|---|---|---|
| `sata-ssd` | 13 | 205 us | 25 us | 420 MB/s | - | a Kingston SUV500 on Windows, measured |
| `nvme` | 64 | 80 us | - | 3,000 MB/s | - | datasheet-typical consumer NVMe, not measured |
| `hdd` | 1 | 100 us | - | 150 MB/s | 1-15 ms by sqrt(distance / 1 TB), + 4.17 ms rotation | a 7200 rpm drive's datasheet shape, not measured |
| `nas` | 16 | 500 us | - | 110 MB/s | - | a 1 GbE share answering from its cache, not measured |

**How `sata-ssd` was set.** A run on that drive (2026-12-05) read 4 KiB at random,
unbuffered, one handle per thread, as the pager reads: 4,675 / 18,180 / 55,720 / 52,847 IOPS at
queue depth 1 / 4 / 16 / 64 (IoRing on an overlapped handle 61-69k at 16-64), and
1 MiB sequential at QD1 at 412 MB/s. QD1 sets service plus one page's transfer at 214 us; the
plateau of about 60k IOPS sets the slots, 13 x 1 / 214 us; the sequential rate sets the link.
The model gives 4.66k / 18.6k / 60.5k / 60.5k IOPS and 416 MB/s
(`device::tests::the_sata_preset_matches_the_measured_ssd` checks it). The stream time comes
from a Windows run without read-ahead: 5,384
pages of `size:>10mb` in 165-179 ms and 55.1k pages of a count in 2.1-2.3 s, 31-42 us a page
with the CPU's share, against 214 us for a page read at random. Without it the model made
reading on demand at a 1 MB cache six times slower than that run measured, and read-ahead's
regression did not show.

**`hdd`.** A random 4 KiB read over the whole drive averages 12.7 ms (79 IOPS); within a 1 GB
index about 5.5 ms; the next page in place 0.13 ms. One slot: no NCQ reordering.

## Against a real run

A pager bug (read pages kept over the pages read ahead) made a 20M index at a 1 MB cache 2.2 times
slower with read-ahead than without on a real Windows SATA SSD, and up to 9 times for single
queries. The model puts the same code at 1.7 times over the whole bench and up to 2.4 times for
single queries: it reproduces the regression, smaller. With the pager as it is, read-ahead takes a third
of the time of reading on demand.

## Running the benchmarks with it

`DISK_MODEL=<preset>[,virtual][,key=value...]` or a full spec, for `paged_bench`,
`tiny_bench` and `hdd_bench`:

```
DISK_MODEL=sata-ssd,virtual paged_bench <work>/store disk 420 --names ram
DISK_MODEL=hdd,virtual READ_AHEAD=0 paged_bench <work>/store disk 420 --names ram
DISK_MODEL=qd=32,lat_us=200,mbps=500 tiny_bench <work>/store config
DISK_MODEL=sata-ssd,qd=4 ...          # a preset with a key changed
SIM_US=200 ...                        # the old form: lat_us=200, nothing else limits it
```

With a model the store's files stay in the OS cache (the device stands in for the disk).
`SIM_US=<n>` is `lat_us=<n>` with unlimited slots and link.

- `paged_bench` prints, after each query's line, a `<class>.reads` line: positioned reads issued,
  the pages they read, the most reads in flight at once, and the modeled ms of the cold first
  screen and of the count with type tabs. At the end, `pager.reads` and `device.model_ms`.
  `TRACE_OUT=<file>` records every read of the store, timed, for `disk_replay`.
- `tiny_bench` adds `model_cold_ms` and `reads` to each first-screen line, and a `pager.reads`
  line with `device.model_ms`.
- `hdd_bench` replays the opening's reads and the queries' through `DISK_MODEL` (default
  `hdd`): `open.device_model_ms`, `search.device_model_ms`, beside its older seek count model.
  `TRACE_OUT=<file>` saves the opening's trace.

## Reading the counters

`PagerStats` (all cumulative except `pages`):

| field | what |
|---|---|
| `hits`, `misses` | page reads from the cache, pages read from disk into it |
| `swept` | pages read by sweeps (`read_all`), not cached |
| `prefetched` | of `misses`, pages read ahead |
| `wasted` | of `prefetched`, pages evicted before anything read them: read-ahead that cost a read and saved none |
| `reads` | positioned reads issued (a run of up to 16 consecutive pages read ahead is one) |
| `bytes` | bytes they read |
| `max_in_flight` | the most reads in flight at once on this machine (`Pager::reset_max_in_flight`) |
| `device_ns` | with a model, its latest completion; in virtual mode the time the device would have taken |

What to look for: `wasted` above a few percent of `prefetched` means read-ahead evicts what it
serves (the bug above read 2-4x the pages with `wasted` near `prefetched`); `misses / reads`
is the pages per read (1 reading on demand, up to 16 read ahead); modeled time against pages
says whether reads overlap (read-ahead) or queue (one slot, or the link).

## The gate

`scripts/disk_gate.py` (gate tier, woken by any index-core library file) runs `examples/disk_gate.rs`: a fixed 500,000-entry index and its Tiny file at the least
cache, 28 queries cold under `sata-ssd,virtual` and `hdd,virtual`, read-ahead on. It compares
pages, `wasted`, reads and modeled ms with `bench/disk_baseline.json` (counts within 2% or 2-4
pages, time within 30% or 2 ms: Tiny's lanes make its times move up to 25% on the hard drive
model). `--update` rewrites the baseline.

## Replaying a trace

`trace_reads_timed` records each read of a saved file: issue and completion time (real time
from the start of the trace), the thread, the kind (demand, read-ahead, sweep, other), file,
offset and length. `write_trace` writes it as TSV (`issued_us, done_us, worker, kind, page, at,
len, file`). `disk_replay <trace> [--open] [spec...]` runs it through each spec in virtual time
and prints the span and the per-read latency p50 and p99, recorded and modeled:

- closed loop (default): each thread issues its reads in order, each after the one before it
  completed plus the gap it left on the recording, so a slower device stretches the trace;
  which thread waited on which other is not recorded and not kept;
- `--open`: each read at its recorded time.

On a trace recorded on the disk a preset was set from, unbuffered, the recorded and modeled columns
say how far the model is from the disk; on any other trace they say what those reads would cost on
each device.

## Recalibrating from a DiskSpd run

`scripts/windows/calibrate.ps1` runs DiskSpd and `scripts/disk_calibrate.py` turns its numbers into a
spec ([windows-calibration.md](windows-calibration.md)). What the model needs, all on the disk the
index lives on, unbuffered (`-Su`, or `-Sh`), 4 KiB random reads (`-r -b4K`) on a file of a
few GB, one thread per outstanding read (`-t<n> -o1`, the pager's way) or one thread at depth
(`-t1 -o<n>`):

1. **QD1 latency**: the mean at `-t1 -o1`. `lat_us` = that minus one page's transfer.
2. **The IOPS plateau**: IOPS at 16, 32 and 64 outstanding. `qd` = plateau IOPS x QD1 latency.
3. **Sequential bandwidth**: 1 MiB sequential reads at QD1 (`-s -b1M -t1 -o1`). `mbps` =
   1 MiB / (time per read - `lat_us`).
4. **Stream service**: 4 KiB sequential reads at QD1 (`-s -b4K -t1 -o1`). `seq_lat_us` = mean
   latency minus one page's transfer.
5. For a hard drive also the mean at `-t1 -o1` over the whole drive and over a 1 GB file:
   they set `seek_max_us` (full stroke) and check `seek_min_us` and `rot_us`.

Then set the preset in `PRESETS`, adjust `the_sata_preset_matches_the_measured_ssd` (or add a
test for the new preset) and refresh `bench/disk_baseline.json` with `--update` in the same
commit. Check the result by replaying a `paged_bench` trace recorded on that disk
(`TRACE_OUT`, then `disk_replay`).

## Limits

- No SSD firmware effects beyond the stream: no garbage collection, no SLC cache running out,
  no thermal throttling, no read disturb. Check against a trace of a real disk now and then.
- No operating system: no Windows cache manager or prefetcher, no Linux readahead, no I/O
  scheduler merging adjacent reads. The pager reads unbuffered on Windows, so the
  model's assumption (every pager read reaches the device) holds there; reads that are not the
  pager's (opening a store, Tiny's direct reads) are not modeled at all.
- No NCQ reordering on the hard drive; a read that arrives earlier but reaches the model later
  never fills an idle gap before reads already placed.
- CPU time is not in virtual time: a query that is CPU-bound shows a small modeled time.
- A model per pager: two pagers (the store's and a Tiny file's) are two devices.
