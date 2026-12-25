# Calibrating a disk on Windows

`scripts/windows/calibrate.ps1` measures a disk with Microsoft's DiskSpd the way the pager
reads it, and writes one JSON; `scripts/disk_calibrate.py` turns that JSON into a
`DISK_MODEL` spec for the simulated device ([device-model.md](device-model.md)). Run
it once per disk, and again after a hardware, firmware or Windows change.

## Before the first run

1. Download DiskSpd 2.x from Microsoft's releases page,
   <https://github.com/microsoft/diskspd/releases> (`DiskSpd.zip`). The script downloads
   nothing by itself.
2. Unzip it; the 64-bit build is `amd64\diskspd.exe`. Put that folder on `PATH`, or pass the
   file with `-DiskSpd`.
3. No administrator prompt is needed. The drive needs `-SizeGB` (default 4) plus 1 GB free.

## Running it

```
set DIZZY_MACHINE=win11-sata
powershell -ExecutionPolicy Bypass -File scripts\windows\calibrate.ps1 -Drive C: -DiskSpd C:\tools\diskspd\amd64\diskspd.exe
python scripts\disk_calibrate.py calibrate-win11-sata-C-<time>.json
```

Pick the drive the index lives on. Close what uses that disk (browsers, sync clients,
Windows Update) and leave the PC alone for the 6 minutes or so it takes.

What it does:

1. Makes a folder `dizzy-calibrate-<random>` at the drive's root and writes a 4 GiB test
   file of non-zero data through the file cache, flushed to the disk. (DiskSpd's own `-c`
   may leave the blocks unwritten, and an SSD answers reads of unwritten blocks without
   reading flash.)
2. Runs DiskSpd, `-Su` (no buffering: `FILE_FLAG_NO_BUFFERING`, what the pager opens its
   files with in `source.rs`; `-Sh` would add write-through, which changes nothing for
   reads), `-w0` (reads only), `-n` (no thread affinity: the pager's workers are not pinned),
   `-L` (latency percentiles), `-W5` warm-up and `-d20` measured seconds, XML output:

   | runs | DiskSpd | why |
   |---|---|---|
   | 4 KiB random, 1, 4, 8, 16, 32, 64 threads, 1 outstanding each | `-b4K -r -t<n> -o1` | the pager's way: each I/O worker makes one blocking read at a time |
   | 4 KiB random, 1 thread, 4..64 outstanding | `-b4K -r -t1 -o<n>` | the same depth from one thread (overlapped), for comparison with published numbers; `-SkipDepth` leaves these out |
   | 4 KiB sequential, QD1 | `-b4K -s -t1 -o1` | a page that continues a stream (`seq_lat_us`) |
   | 1 MiB sequential, QD1 | `-b1M -s -t1 -o1` | the link's bandwidth (`mbps`) |

3. Deletes the folder and the test file, also when DiskSpd fails or the script is stopped
   with Ctrl+C (a DiskSpd stopped that way may hold the file for a few more seconds; the
   script then says so and the folder is left to delete by hand).
4. Writes `calibrate-<machine>-<drive>-<time>.json` (or `-Out`) and keeps every run's raw XML
   in `<that>.json.xml\`. `-ParseOnly <that folder> -Out <file>` rebuilds the JSON from the
   XML without measuring again.

## The JSON

```
{"schema": 1, "tool": "diskspd", "diskspd_version": "2.x", "utc": "...",
 "machine": "win11-sata", "os": "...", "cpus": 8, "drive": "C:",
 "disk": {"model": "KINGSTON SUV500...", "bus": "SATA", "media": "SSD"},
 "file_bytes": 4294967296, "seconds": 20, "warmup": 5, "flags": "-w0 -Su -L -n -d20 -W5",
 "random_4k": [{"name": "rand4k-t1-o1", "form": "threads", "threads": 1, "outstanding": 1,
                "qd": 1, "block": 4096, "seconds": 20.0, "reads": 93500, "iops": 4675.0,
                "mbps": 19.1, "mean_us": 213.9, "p50_us": 201.0, "p90_us": 240.0,
                "p99_us": 410.0, "p999_us": 1210.0, "max_us": 9800.0}, ...],
 "seq_4k": {...}, "seq_1m": {...}}
```

IOPS and MB/s are summed over every thread's reads and divided by DiskSpd's measured seconds;
the latencies are DiskSpd's read percentiles (its `Latency/Bucket` entries for 50, 90, 99, 99.9
and 100) and mean, in microseconds.

## From the JSON to `DISK_MODEL`

`python scripts/disk_calibrate.py calibrate.json` prints the spec and the model's IOPS at each
depth beside the measured ones. It follows device-model.md's recipe, with one thread per
outstanding read:

- `lat_us` = QD1 mean latency minus one page's transfer (4 KiB at `mbps`);
- `seq_lat_us` = the 4 KiB sequential mean minus one page's transfer;
- `mbps` = 1 MiB / (the 1 MiB sequential mean - `seq_lat_us`): a sequential read continues
  its stream, so it pays the stream's service time, not a random read's;
- `qd` = the most IOPS at 16 or more outstanding x the QD1 latency.

The three times depend on each other through the page's transfer; a few rounds of
substitution settle them. Checked against the numbers the `sata-ssd` preset was set from by
hand (4,675 / 18,180 / 55,720 / 52,847 IOPS at QD 1 / 4 / 16 / 64, 412 MB/s at 1 MiB,
a stream page about 35 us): it gives `qd=12,lat_us=204,seq_lat_us=25,mbps=416`, against the
preset's `qd=13,lat_us=205,seq_lat_us=25,mbps=420` (13 slots there came from the IoRing
runs' 61-69k IOPS, which the pager does not use). The model then gives 4,675 / 18,700 /
56,100 / 56,100 IOPS and 412 MB/s.

Then:

```
set DISK_MODEL=qd=12,lat_us=204,seq_lat_us=25,mbps=416,virtual
target\gate\examples\paged_bench.exe work\store disk 450 --names ram
```

To make it a preset, follow "Recalibrating from a DiskSpd run" in device-model.md: set it in
`PRESETS`, adjust the preset's test and refresh `bench/disk_baseline.json` in the same
commit. Check the result by replaying a trace recorded on the same disk (`TRACE_OUT`, then
`disk_replay`).

## If a run fails

`calibrate.ps1` is written for Windows PowerShell 5.1 and was checked against DiskSpd's XML format,
but not yet run on a real machine. The raw XML in `<out>.json.xml\` and `-ParseOnly` let it be
fixed without measuring again. `disk_calibrate.py` has a self-test in the fast tier.
