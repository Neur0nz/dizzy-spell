# Build memory: what each step holds, the knobs, and the page cache

What an index build holds in memory at each step, which settings bound it, and what it leaves in
the operating system's file cache. The memory lines themselves are explained in
[memory.md](memory.md). The numbers are from December 2026, Linux, 4 cores.

## Which build runs when

| Case | Path | Bounded by |
|---|---|---|
| Auto with room for the staged build (below), or a memory limit the index fits | `FirstIndex` gathers the crawl, spilling sealed chunks past `SPILL_OVER` (256 MiB); a stage snapshot is built at 65,536 entries and at every 4x after; the last snapshot is a whole base built in memory, then `Store::create` streams it to disk | Nothing: the base and its build scratch |
| A memory limit the first index would pass (`entries x BUILD_BYTES_PER_ENTRY > limit`, so past about 8.4M entries at 1 GiB) | The same crawl, spilling past the build grant (a quarter of the limit); no stage past that size; `FirstIndex::save` writes the store from the chunks, then the walk opens it | The build grant: each step holds about one grant plus the folder tables |
| Auto without room for the staged build: `entries x STAGED_BYTES_PER_ENTRY` (192) passes half the memory the process has (below) | The save path above, with half the room as its limit and a grant of a quarter of that, at most 256 MiB; the stages taken before it passed stay shown | The grant, as above; then the saved index opens whole in RAM, as under Auto it always does (1.5 GB at 20M) |
| Tiny profile, first build | The same crawl; `FirstIndex::write_tiny` writes the tiny file | The grant (sorts spill to files beside the tiny file) |
| Tiny profile, from a saved index | The engine opens the store (rows on disk), catches up, then `Tiny::write_within` writes from that open index | The open index plus the grant |
| Segment merge | The writer thread, with `Writer::merge_part`: about two new segments built beside the old ones, published, then the next two ([below](#a-merge-two-segments-at-a-time)) | `WriterOptions::merge_segments` (2), once readers let go of what each part replaced |
| Dictionary rewrite | `Writer::rewrite_dictionary`: every segment built beside the old ones | Not bounded: more than a base again |

## What each step holds (20M NAS-like entries, 1 GiB limit, Linux)

`nas_store 20000000 <work> root.src win10-1507.src save`, with `RSS_TRACE` and
`DIZZY_PHASES=trace`
(below). Resident MB, the most in each step; "page cache" is the memory cgroup's file pages
at the same time (the spill, the scratch files and the store being written).

| Step | Resident | Heap in use | Heap free (kept by the allocator) | Page cache | What it is |
|---|---|---|---|---|---|
| Crawl | 375-406 | 423-449 | 3-4 | 0.5-0.9 GB | Entries since the last seal (about 32 B each plus the name), and sealing them; peaks at the first spill, then 60-180 MB |
| Merge names | 65 | 102 | 2 | 1.6 GB | The chunks' sorted runs merged into raw names on disk |
| Write names | 208-210 | 285-294 | 8-9 | 3.0 GB | Page layout, byte-pair counts, then signatures a band of `grant` at a time |
| Number folders | 89-97 | 122-144 | 7-10 | 2.8 GB | Parent and name per folder, numbered depth first (about 20 B per folder) |
| Sort rows | 385-392 | 413-424 | 7-10 | 2.8 GB | A run of `grant` bytes of rows being sorted, plus the folder tables |
| Write segments | 272-385 | 321-413 | 7-9 | 3.2 GB | The runs' merge and up to four segments being finished |

Peak 435 MB against a 1 GiB limit; at 50M entries the same save peaks at 481 MB, at the row sort
and the segments.

The staged path (no limit) at the same size peaks at **3.17 GB**, because the engine keeps the
stage it shows until the next exists (`Engine::show_stage`): at 20M the last stage, 16.7M entries,
is held through the whole build of the 20M base. `nas_store ... keep-stages` measures that. With
each stage dropped before the next is built, as `perf crawl` and plain `nas_store` do, it is
1.94 GB.

## Auto: a bound from the memory there is

With no limit set, the staged build keeps the stage it shows while it builds the next (below),
which at 20M NAS-like entries is 3.17 GB. On a machine without that memory free the build was
killed (Linux without swap, a cgroup or job limit) or paged out (Windows). So when a first
index is built for a saved index under Auto, the engine reads once, as the walk starts, the room
the process has (`memory::room_for_process`):

- Linux: `MemAvailable`, or less when the process's memory cgroup has a limit: the room under
  `memory.max` and `memory.high` (cgroup v2, its own and every one above) or
  `memory.limit_in_bytes` and `hierarchical_memory_limit` (v1), less what the cgroup holds that
  the kernel cannot take back (all but its file pages, and of those the tmpfs ones);
- Windows: `GlobalMemoryStatusEx`'s available physical memory, or less when the process is in a
  job object with a commit limit (`JOB_OBJECT_LIMIT_PROCESS_MEMORY`, less its private bytes;
  `JOB_OBJECT_LIMIT_JOB_MEMORY`, less the most the job has committed).

Half of that is the build's limit (`limit::build_limit`), and an entry is taken to cost
`STAGED_BYTES_PER_ENTRY` (192 B) on the staged path. Past `limit / 192` entries the walk takes
no more stages and saves as it builds, exactly as under a set limit; below that nothing changes.
With 2 GiB of room or more the grant is the 256 MiB the staged path always spills at. When the room
cannot be read (other platforms), nothing bounds the build. A set limit is used as it is and the
room is not read.

The staged peak was 158 B an entry at 20M NAS-like entries and 238 B at 2M entries of a tree with
one folder in three, where fixed costs weigh more. 192 sits between them, and taking only half
the room leaves a factor of two for an estimate that is off and for the rest of the machine
growing meanwhile. So 20M entries keep the staged path with 7.2 GiB or more of room, and are saved
as they are built below that.

A 2M-entry first index under a 420 MiB cgroup cap was killed on the staged path and finishes
with this bound, in about the time it takes uncapped. The bound covers what the build allocates,
not the kernel's cache of the tree it walks: with that cache cold, the walk's dentries and inodes
are charged to the capped cgroup too, and it can still be killed.

The saved index is then opened within `limit::auto_limit`: half the room, never under a quarter
of the machine's memory.

## How a first index ends, and the drive

A walk does not know how large the tree is until it is done, so the choice is made then, and
again if a write fails (`room::FirstEnding`; the walk is never repeated for it):

1. The tiny file, when that is the profile, or under Auto when the index cannot fit the limit
   however it is laid out (at `LEAST_PER_ENTRY`, 10 B an entry, the least any index was measured
   to need; with no limit set, against half the machine's memory), or has
   more names than a store takes (4 GiB of distinct names, some 130M NAS-like entries).
2. Saved as it is built, when it is past the build's bound.
3. Built in memory, and saved after.

1 and 2 are passed over when the drive has no room for them beside a reserve of 1 GiB (a quarter
of what is free under 4 GiB). When nothing fits, the walk stops, as soon as what it has found is
enough to tell, and says how much is needed. While anything is written, `KeepFree` holds the
reserve: a write that would go into it fails as on a full drive, and leaves no files.

| Bytes an entry | `nas_store` 5M | 20M | `root.src` as files, 875k |
|---|---|---|---|
| Saved index | 87 | 88 | 29 |
| Most on the drive while saving (with the spill file) | 162 | 163 | 29 (nothing spilled) |
| Tiny file | 186 | 168 | 71 |
| Most on the drive while writing the tiny file (with the spill file) | 448 | about 417 (372 measured without the spill file) | 168 |

`room::Need` estimates these from the entries and the bytes of their distinct names.

## The knobs

| Knob | Where | Default | What it bounds |
|---|---|---|---|
| `SPILL_OVER` | `index_core::SPILL_OVER`, `FirstOptions::spill_over` | 256 MiB; under a limit, the build grant; under Auto with less than 2 GiB of room, the Auto grant | Entries a first index holds before it spills; once spilling, chunks are sealed every `over / 120` entries |
| Build grant | `Budget::build_grant` | A quarter of the limit, at least `MIN_BUILD_GRANT` | Each step of `FirstIndex::save` and of the tiny write |
| `BUILD_BYTES_PER_ENTRY` | `ingest` | 128 | When a walk under a limit saves as it builds instead of taking stages |
| `STAGED_BYTES_PER_ENTRY`, `STAGED_SHARE_OF_ROOM` | `engine::limit` | 192, a half | Under Auto, when a first build saves as it builds: past `entries x 192` > half the room |
| `Engine::pretend_room`, `ROOM_MB` of `perf first-index` | `engine` | the system's | The room the Auto bound is taken from, for tests and benches |
| `names_over`, `rows_over` | `WalkOptions` | the limit, when the save would compress or page anyway | Stages hold names compressed and rows in scratch files |
| `scratch_on_disk` | `WalkOptions`, set by the engine to the save folder | None in `WalkOptions::default` | Spill and scratch files leave a temporary folder held in memory (below) |
| `M_MMAP_THRESHOLD` | `engine::tune_allocator`, called by the window's and the command line's `main` | 1 MiB | glibc: blocks of 1 MiB or more are mapped alone and unmapped when freed |
| `DIZZY_PHASES=trace` | `index_core::phases` | off | Prints when each build step started and ended (`phase.<name>`) on stderr, since the Unix epoch, to line up with a trace; `nas_store` ends with each step's costs, as with `DIZZY_PHASES=1` |
| `MEM_TRACE=<file>` | `nas_store` | off | Commit, page faults and resident size every 10 ms; `scripts/save_steps.py <file> <stderr>` gives each save step's most commit and resident and its faults |

## The allocator: already tuned in the app, not in the benches

With glibc's defaults the 20M save peaks at 638 MB [551-708] though its heap in use never passes
423 MB. glibc's mmap threshold starts at 128 KiB and moves up to the size of the largest mapped
block freed, up to 32 MiB, so after the first freed buffer every smaller block comes from the heap
and stays there. The app fixes the threshold at 1 MiB (`engine::tune_allocator`,
[memory.md](memory.md#the-allocator)): freed buffers go straight back to the system, the peak is
435 MB, and the crawl takes 10 to 25% longer, since fresh mappings are faulted in and zeroed
again.

`nas_store` applies the same settings (`testkit::bench::tune_like_app`; an engine test keeps the
two equal) and `perf crawl` calls `engine::tune_allocator`; `BENCH_MALLOC=default` keeps glibc's
own, to compare.

Tried and not kept:

- `malloc_trim` between steps, `MADV_DONTNEED` on drained buffers, `shrink_to_fit`: the freed
  buffers are already unmapped, so there is nothing left to return.
- Other allocators: jemalloc and mimalloc peak higher than glibc in a build.
- Huge pages (`GLIBC_TUNABLES=glibc.malloc.hugetlb=1`): a 5M build went from 1196 to 1130 ms, but
  the base holds 240 MB rather than 213.
- A flat table for the three-byte counts instead of the hash map: half the CPU of that step, but a
  run's peak goes from 867 to 895 MB at 6M entries.
- OnPair (the crate `onpair` 0.0.3) for compressed names: 0.311 of the raw bytes against our 0.328
  with 93,000 real names, and the same 0.139 with 1.8 million.

## The page cache a build makes

What the memory cgroup counts beside the process (Linux, `scripts/memlimit.py --stat`, and
`nas_store`'s `cgroup.anon_peak` / `cgroup.file_peak` lines):

- **Save path at 20M:** anonymous 0.4 GB, file pages up to 3.2 GB: the spill (0.9 GB, kept until
  the first index is dropped), the save's scratch (names, remap, runs; about 0.6 GB, each freed
  when its file closes, since scratch files are unlinked at once) and the store (1.76 GB, which
  stays cached after the build).
- **Tiny first build at 20M:** anonymous 0.4 GB, file pages up to 5.9 GB (the 4.1 GB tiny file and
  the sorts' scratch).

Under a cap the kernel takes these pages back: the 20M save under a 640 MiB cgroup cap finished
every time, within a few seconds of its uncapped time. So the file pages are the build's footprint
only until something else needs the memory. Dropping them as we go
(`posix_fadvise(POSIX_FADV_DONTNEED)`) could save at most those few seconds under pressure, and
costs a cold read of the store when the walk opens it right after; not done.

**Except when the temporary folder is a tmpfs.** /tmp is one on Fedora, Arch and Debian 13. There
the spill and scratch files are shared memory: they count like the process's own memory and,
without swap, the kernel cannot take them back. The same 20M save with its spill in a tmpfs under
the same 640 MiB cap was killed (exit 137). The walk therefore puts them beside the saved index when
`ingest::in_memory_fs` says the temporary folder is a tmpfs or ramfs
(`FirstOptions::scratch_on_disk`, which the engine sets to the save folder). The files are unlinked
as soon as they are made, so nothing shows in that folder, and a crash leaves nothing.

## A merge, two segments at a time

A segment holds about a million rows, and changes all over the tree touch every one of them.
Written in one go, a merge would hold about a base again beside the segments it replaces. So it
writes about two segments, publishes a snapshot with them in place, and goes on with the next two
in tree order. The entries, their order and every ID stay the same after each part, so a
reader sees nothing but a new version.

- **Readers.** What a part replaced is freed when the last reader lets go of it, and a window goes on
  with the snapshot it read for a second or more. So the next part waits until the base it replaced
  is gone, at most `ThreadOptions::merge_wait` (2 s). It does not wait once the changes since come
  to ten times what makes a merge due: a flood is merged as it comes.
- **Changes** queued while a part is written are applied and published before the next one, so they
  wait for one part (0.2 s at 10M entries), not for the whole merge.
- **Saving.** Only the last part writes a checkpoint; the log records the others as a version with
  no changes. So a merge writes to the drive what it did in one go. After a crash between two
  parts, opening reads the files from before the merge and replays the log, which gives the same
  entries and IDs, and merges again when that is due. With the rows on disk, each part's segments
  are written at once, since their rows are then read from there.
- **An end.** A merge goes on only while segments or new folders that were there when it began are
  left to write, each at most once, so it ends however often the tree changes. At most that is a
  pass over the index, when changes come to every segment meanwhile.

With 1% of the tree added all over it as one batch (`perf merge <source> <entries> <work> wide
<reader>`), the merge holds about 100 MB beside a 305 MB index at 10M entries and 150 MB beside
607 MB at 20M, where merging in one go held 226 and 446 MB, for the same CPU and the same bytes
written. It ends later with a window open (5 s against 1 s at 10M), because each part waits for the
window to let go. Up to about 2.5M entries it is one part.

Two segments a part keep two cores busy and publish half as many versions as one, each of which has
an open window search again.

Segments come out evenly: a part writes as many segments as come nearest to a million rows
each, all about as large. Cutting at a million left a small one behind each time a full segment
gained a few rows.

## Tiny: the write from a saved index

`tiny_bench <store>` opens the store, then writes the tiny file from it. The write adds about its
grant's worth on top of the open index (440 to 550 MB at 20M entries with a 256 MiB grant). In the
app the index is already open for searches while the file is written. `OPEN_LIMIT_MB=1024` opens the
store as the app does under the tiny profile, with its rows on disk.

## Not bounded yet

- **The staged path keeps the shown stage during the next build** (above): 3.17 GB at 20M
  NAS-like against 1.94 GB without it. Bounded under Auto only where it would not fit (see
  "Auto: a bound from the memory there is"); with the memory for it, it still takes 3.17 GB.
- **The dictionary rewrite** builds every segment beside the old ones. `perf core` at 10M entries
  of the folder-heavy /usr copy, all in RAM (base 372 MB), one run: 453 MB over the resident size,
  1.2 times the base, so about 0.9 GB at 20M if it scales with it (not measured paged). Bounding it
  by the grant with the spill files (it is a first build from the living entries) is not done.
  Rewriting it a few segments at a time, as a merge does, does not work: every segment holds IDs of
  the one dictionary.
- **A merge beside a reader that does not let go**, such as a long search inside files, still holds
  every segment twice at the end: the reader's index is whole.

## On Windows

| Linux here | Windows | What it means there |
|---|---|---|
| glibc, `M_MMAP_THRESHOLD` 1 MiB | The process heap (Rust's `System` is `HeapAlloc`) | Blocks above the heap's `VirtualAlloc` threshold (about 1 MB in a 64-bit process) are committed alone and released on free, and the heap decommits large free blocks, so a build should look like the tuned Linux numbers |
| Spill in `/tmp`, unlinked | `%TEMP%`, `FILE_ATTRIBUTE_TEMPORARY` and `FILE_FLAG_DELETE_ON_CLOSE` (`spill::scratch_file`) | The cache manager holds back writing the file while there is room: its dirty pages stay in the system cache's working set and then on the Modified list, outside the process's working set and commit, and the modified page writer writes them out under pressure, so no pagefile is involved. Task Manager shows them under "Modified" in the memory composition |
| Store files in the page cache | The system cache, then the Standby list | Not in the working set, private bytes or the commit charge |
| tmpfs `/tmp` | A RAM disk as `%TEMP%` (rare) | `in_memory_fs` is false on Windows; not handled |
| `posix_fadvise(SEQUENTIAL / DONTNEED)` | `FILE_FLAG_SEQUENTIAL_SCAN` on the spill and scratch reads | Larger read-ahead, and pages behind the read leave the cache sooner. Not used and not measured; the spill is read once front to back |
| `MADV_DONTNEED`, `malloc_trim` | `OfferVirtualMemory`, `DiscardVirtualMemory`, `HeapCompact` | Nothing to apply: with large blocks released on free there is no idle buffer to offer during a build |
| Auto's room: `MemAvailable`, cgroup limits | `GlobalMemoryStatusEx` (`ullAvailPhys`), and the job object's commit limit when there is one (`QueryInformationJobObject`) | A staged build past the memory available is paged out there rather than killed, so the bound saves the paging (and the rest of the machine's working sets). Under a job's commit limit, a staged build's commit is above its working set (the heap commits a vector's whole capacity: est. 0.3-0.4 GB more at 20M), so the half share is the margin |

The numbers on this page are from Linux. `nas_store` and `perf first-index` run there as below;
compare `peak` (the peak working set) with the Linux numbers above, and sample
`\Memory\Modified Page List Bytes` to see what the spill holds.

## Measuring it again

```
cargo build --profile gate -p index-core --example nas_store
RSS_TRACE=save.rss DIZZY_PHASES=trace python3 scripts/memlimit.py --limit 8G --stat -- \
    target/gate/examples/nas_store 20000000 <work> root.src win10-1507.src save
```

The two `.src` files are trees frozen with `perf freeze`. Variants: `BENCH_MALLOC=default` (glibc's
own settings), `--limit 640M` for `memlimit.py` (the
page cache under a cap), `SPILL_DIR=/dev/shm/<dir>` (the spill in a tmpfs: killed under that cap),
`keep-stages` in place of `save` (the staged path as the engine holds it), `tiny`. Alternate the
variants run by run and take medians. The trace's columns: seconds, resident, anonymous resident,
heap in use, heap free, cgroup anonymous, cgroup file (MB); `cgroup.*_peak` lines end the output.

The Auto bound in the engine (2M entries of a frozen tree written to disk once):

```
cargo build --profile gate -p engine --example perf
target/gate/examples/perf materialize <corpus.src> 2000000 <tree>
target/gate/examples/perf first-index <tree> <store>                        # room: staged
ROOM_MB=600 target/gate/examples/perf first-index <tree> <store>            # saved as built
python3 scripts/memlimit.py --limit 420M --stat -- target/gate/examples/perf first-index <tree> <store>
ROOM_MB=10000000 python3 scripts/memlimit.py --limit 420M -- target/gate/examples/perf first-index <tree> <store>   # without the bound: killed
```
