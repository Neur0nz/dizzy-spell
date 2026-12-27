# Summary

[Dizzy Spell](README.md)

# Using it

- [Installing](guide/install.md)
- [The window](guide/window.md)
- [Search syntax](guide/search-syntax.md)
- [Search inside files](guide/inside-files.md)
- [Sums and commands](guide/sums-and-commands.md)
- [System settings](guide/system-settings.md)
- [Disk space](guide/disk-space.md)
- [What is running](guide/processes.md)
- [The command line](guide/command-line.md)
- [Network shares](guide/network-shares.md)
- [Two keyboard layouts](guide/keyboard-layouts.md)
- [Keyboard shortcuts](guide/shortcuts.md)
- [Where things are kept](guide/files.md)

# How it works

- [How the parts fit together](architecture.md)
- [The algorithms](algorithms.md)
- [The results, and how to read them](perf/results.md)
- [What is indexed](design/what-is-indexed.md)
- [Usage ranking](design/usage-ranking.md)
- [Reading files for content:](design/search-inside-files.md)
- [Typing on the wrong layout](design/two-layouts.md)
- [Design system](design/design-system.md)

# Working on it

- [What the checks guarantee](verification/harness.md)
- [Measuring speed and memory](perf/README.md)
  - [Running the benchmarks](perf/benches.md)
  - [The least time a walk can take](perf/floors.md)
  - [Memory: what the numbers mean](perf/memory.md)
  - [Memory while building the index](perf/build-memory.md)
  - [Search inside files: costs](perf/content.md)
  - [The window's own speed](perf/window.md)
  - [Bench history](perf/history.md)
  - [The simulated device](perf/device-model.md)
  - [Read faults and slow disks](perf/faultfs.md)
  - [Calibrating a disk on Windows](perf/windows-calibration.md)
  - [Tracing disk I/O on Windows](perf/windows-tracing.md)
