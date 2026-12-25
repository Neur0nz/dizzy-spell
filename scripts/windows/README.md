# Windows latency probes

Run against a running `dizzy-spell` window. Each probe moves the pointer or resizes the
window, so keep your hands off the mouse while one runs.

- `hover-probe.ps1 -Label <name>`: moves the pointer from row to row and times how long
  until the row under it is painted with the hover colour.
- `resize-probe.ps1 -Label <name>`: widens and narrows the window and times how long until
  the newly uncovered strip is painted.

Start the app with `DIZZY_NO_DESK=1 DIZZY_NO_SAVE=1 DIZZY_QUERY=rs DIZZY_WIDTH=1200
DIZZY_HEIGHT=760` and a folder full of `.rs` files as its only argument, so the list is full.
Compare graphics paths with `WGPU_BACKEND` (`vulkan`, `dx12`) and `ICED_PRESENT_MODE`
(`fifo`, `mailbox`, `immediate`, `no_vsync`).

# Disk calibration and tracing

- `calibrate.ps1 -Drive C: [-DiskSpd <path>\diskspd.exe]`: measures the drive with DiskSpd as
  the pager reads it and writes one JSON for `scripts/disk_calibrate.py`
  (docs/perf/windows-calibration.md). Downloads nothing; DiskSpd comes from
  https://github.com/microsoft/diskspd/releases.
- `dizzy-io.wprp`: a WPR profile for disk I/O, file I/O and hard faults around a benchmark
  (docs/perf/windows-tracing.md).
