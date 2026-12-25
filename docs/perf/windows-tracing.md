# Tracing disk I/O and page faults on Windows

How to record what a benchmark did to the disk, with Windows Performance
Recorder (WPR), and read it with Windows Performance Analyzer (WPA) or as CSV. Use it when a
number from [benches.md](benches.md) needs explaining: a cold query slower than its pages
say, read-ahead that may be queueing in front of demand reads, faults after a trim. To
measure the disk itself, use [windows-calibration.md](windows-calibration.md) first: a trace
is read against the disk's own latency at each depth.

## Tools

- `wpr.exe` is part of Windows 10 and 11 (`C:\Windows\System32`).
- WPA and `wpaexporter.exe` come with Windows Performance Analyzer: from the Microsoft Store,
  or the Windows Performance Toolkit in the Windows ADK. `wpaexporter.exe` sits next to
  `wpa.exe`.
- Recording needs an administrator prompt. Nothing else runs as administrator; the benchmark
  can run from a normal prompt while the trace records.

## Recording

`scripts/windows/dizzy-io.wprp` is a small profile: disk requests (issue and completion),
file I/O, hard faults, thread switches and CPU samples, with stacks on disk-read issue, file
reads, hard faults, switches and samples. Check once that this WPR reads it:

```
wpr -profiledetails scripts\windows\dizzy-io.wprp!DizzyIO
```

Then, from an administrator prompt in the repository:

```
wpr -start scripts\windows\dizzy-io.wprp!DizzyIO -filemode
set "ONLY=size:>10mb"
target\gate\examples\paged_bench.exe work\store disk 450
wpr -stop paged-size10mb.etl "paged_bench size:>10mb, disk 450"
```

`wpr -cancel` drops a recording that went wrong. If `-profiledetails` refuses the file, the
built-in profiles record the same events (with more besides):

```
wpr -start GeneralProfile -start DiskIO -start FileIO -filemode
...
wpr -stop paged.etl
```

(The quotes keep `cmd` from reading `>` as a redirection.) Keep a trace to one benchmark step: `ONLY=<query label>` runs one `paged_bench` query,
`--typing-only` only the typing; `perf idle <dir> <case>` is one case already. A verbose
trace grows by tens of MB a second with sampling on. Note what else ran on the PC; a
browser's disk reads show up in the same tables (filter by process).

## Reading it in WPA

Open the `.etl` in WPA. Load symbols only if the stacks matter (Trace, Configure Symbol
Paths; add `target\gate\examples` for the benchmark's own `.pdb`).

| Question | Where | What to compare |
|---|---|---|
| Did requests queue? | Storage, **Disk Usage**: table *Utilization by Process, Path Name, Stack* | per request, **IO Time** (issue to completion, so including any wait in the OS and the disk's queue) against **Disk Service Time** (the time the disk itself took, which WPA measures from the later of the issue and the previous completion). IO Time well above the service time is queueing: more reads in flight than the disk serves at once. Compare the service time with the calibration's QD1 latency, and the number in flight with its IOPS plateau |
| How many reads, how big, from where? | Disk Usage, columns Size, Offset, Path Name, Thread | the pager's own counters for the same run (`pager` line: `misses`; with a device model `reads` and `bytes`). Reads by other paths or stacks are not the pager's: opening the store reads each file whole through a buffered handle |
| Read-ahead or demand? | Disk Usage, *Init Stack* (needs symbols) | which pager function issued the read: a read-ahead run in front of a query's demand reads is the read-ahead regression's signature |
| Which file reads reached the disk? | Storage, **File I/O**, by Process, Thread, Type, with Duration | a file read with no disk request under it was served from the file cache (buffered handles only; the pager's handles are unbuffered) |
| Hard faults | Memory, **Hard Faults**, by Process, Thread, File | a hard fault read the disk (the pagefile, or a mapped file). After `perf idle <dir> trim` on Windows they should be few: `EmptyWorkingSet` moves pages to the standby list, so they come back as soft faults |
| Soft faults | not in this profile per fault | the process's total is the benchmark's `faults` line (`testkit::bench::mem().faults`, soft and hard together); soft = that minus the hard faults above. Per thread they need the kernel's all-faults events, for example `xperf -on PROC_THREAD+LOADER+HARD_FAULTS+ALL_FAULTS -f faults.etl` ... `xperf -d faults-merged.etl` (not tried) |
| Who waited | CPU Usage (Precise), by Thread, with Ready Time and Waits | a query thread waiting on a disk read while the I/O workers are busy with read-ahead |

## Exporting to CSV

`wpaexporter` writes the tables of a WPA profile as CSV, so numbers can be compared without
WPA open. Make the profile once:

1. In WPA, open the tables above (Disk Usage, File I/O, Hard Faults) and keep the columns to
   export, for example for Disk Usage: Process, Thread, Path Name, IO Type, Offset, Size,
   Init Time, Complete Time, IO Time, Disk Service Time.
2. Profiles, **Export**, and save it as `dizzy-io.wpaProfile` (it is tied to the WPA version
   that wrote it; keep it next to the traces rather than in the repository).

Then, for each trace:

```
wpaexporter -i paged-size10mb.etl -profile dizzy-io.wpaProfile -outputfolder csv\paged-size10mb
```

One CSV per table. In the Disk Usage CSV, IO Time minus Disk Service Time per request is the
time it queued; its median and p99 over a query's reads, against the calibration's latency
at the depth the pager ran at, say whether the queueing is the disk's or ours.

## With the device model

`TRACE_OUT=<file> paged_bench ...` records the pager's own reads with issue and
completion times, and `disk_replay` runs them through a device spec. Recording a WPR trace and
`TRACE_OUT` in the same run gives the same reads twice: the WPR side says what the disk did
with them, the replay what the model would have done. Their per-read latencies (p50, p99)
should agree within the calibration's spread; where they do not, the model is missing
something (SSD firmware, Windows' own queueing).
