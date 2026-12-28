# Memory: what each number means and where a gap comes from

How to read the memory lines of the benches and tests, how to find what holds memory that the
index's `Budget` does not count, what the app asks of the allocator, and the rules for new code.
The benches themselves are in [benches.md](benches.md), and what a build holds in
[build-memory.md](build-memory.md).

## The numbers

| Name | Where it comes from | What it counts |
|---|---|---|
| `rss` | `testkit::bench::mem().resident`: `VmRSS` on Linux, the working set on Windows | Every resident page of the process: heap, stacks, the program, and file pages it has mapped |
| `rss_anon` | `mem().anon`: `RssAnon` on Linux, the private working set on Windows | Resident pages only this process uses. On Linux this is the heap and stacks; the store's files, read with `pread`, are not in it |
| `commit` | `mem().commit`: `VmData` on Linux, private bytes on Windows | Memory asked for, touched or not. On Windows it is what Task Manager calls the process's memory and what a job's commit limit counts |
| `private` (`perf memory`) | `engine::process_memory`: `RssAnon + VmSwap` on Linux, private bytes on Windows | The nearest the two systems have to one number; the `perf memory` ratios are taken against it |
| `budget.<tag>` (`paged_bench`) | `Pager::budget()` | What the index charges to its memory limit, by tag: `resident` (what stays in RAM), `cache` (the pager's page cache), and the rest |
| `index.bytes`, `index.parts` | `Snapshot::bytes()` | The index's own count of its heap, by part |
| `heap.in_use` | `testkit::bench::heap()`: glibc `mallinfo2` `uordblks + hblkhd`; Windows `HeapSummary` allocated | Bytes the program holds through the allocator, with the allocator's headers |
| `heap.free` | glibc `fordblks` (all arenas); Windows committed minus allocated | Freed memory the allocator keeps for reuse. **This is the retained part**: resident and counted by no budget until a trim. A trim gives the pages back but glibc still counts the blocks as free, so after one read `rss`, not this |
| `heap.free_main` | glibc `malloc_info`, first `<heap>` | The part of `heap.free` in the main arena; the rest sits in the threads' arenas |
| `heap.releasable` | glibc `keepcost` | Free memory at the top of the main arena, which a trim certainly returns |
| `heap.from_os` | glibc `arena + hblkhd`; Windows and mimalloc committed | What the allocator holds from the system |
| `heap.arenas` | glibc: number of `<heap>` in `malloc_info`; Windows: `GetProcessHeaps` | glibc makes a new arena when threads contend; each keeps its own free memory |
| `trim_returned` (`perf memory`), `mem.trimmed` (`paged_bench`) | resident size before and after `testkit::bench::trim()` | What the allocator was keeping that it could give back |

`testkit::bench::memory_lines(prefix)` prints the process and heap lines in the benches'
`name<TAB>value<TAB>unit` shape, which `scripts/bench_runs.py` and
`scripts/perf_report.py compare` read. `paged_bench` prints them at four points: `mem.open`
(opened and warmed), `mem.queries` (after every query), `mem.idle` (after `IDLE_MS`, default
2000 ms, of nothing) and `mem.trimmed` (after a trim). `perf memory` prints them for each phase
as `memory.<phase>.untrimmed.*`, before the trim its ratios are taken after, and
`memory.<phase>.trim_returned`.

`MALLOC_TRIM=1` makes `paged_bench` trim before every point, so each shows what is held rather
than what was held once. `testkit::bench::trim()` is glibc's `malloc_trim(0)` (every arena),
`HeapCompact` of the Windows process heap, and with the `mimalloc` feature `mi_collect(true)`.

## Attributing a gap between `rss` and the Budget

The Budget counts the index. Three things it does not count can make `rss` larger:

1. **Freed memory the allocator keeps.** Read `heap.free` (and `heap.free_main` against it);
   then trim and see what `rss` drops by (`mem.trimmed`, `trim_returned`, or `MALLOC_TRIM=1`).
   If `rss` falls to about `budget.resident + budget.cache` plus a few tens of MB, the gap was
   retention, not a leak or an uncounted structure.
2. **Scratch of work in flight.** A query's or a merge's temporary memory is not charged to the
   Budget. The counting allocator tests state how much it may be (below).
3. **Memory nobody frees.** `heap.in_use` minus `index.bytes` after the queries, with the
   handles dropped, should stay small; if it grows from run to run, something is kept.

To see the arenas themselves, `testkit::bench::malloc_info()` returns glibc's XML report (one
`<heap>` per arena, with its free blocks by size); a bench can print it at any point.

glibc can be tuned without a rebuild, to check whether its arenas cause a gap:

```
GLIBC_TUNABLES=glibc.malloc.arena_max=2 target/gate/examples/paged_bench <store> auto 450
GLIBC_TUNABLES=glibc.malloc.trim_threshold=1048576 target/gate/examples/paged_bench <store> auto 450
```

### Which code allocates it: heaptrack

heaptrack records every allocation with its call stack. Use it on a small store, because it
slows the run several times:

```
target/gate/examples/perf save <source> 2000000 work2m
heaptrack -o work2m/paged target/gate/examples/paged_bench work2m/store auto 120
heaptrack_print work2m/paged.zst | less          # peak, most allocations, leaks by call stack
heaptrack_print --print-peaks 1 --print-allocators 0 work2m/paged.zst | head -60
```

It writes `.zst` or `.gz` depending on its build. Build with line numbers
(`CARGO_PROFILE_GATE_DEBUG=line-tables-only cargo build --profile gate ...`, in a target
directory of its own so the usual build is not rebuilt). heaptrack, like Valgrind's DHAT, sees
only malloc-family calls, not the pager's own mappings. `heaptrack -p <pid>` attaches to a
running process, and `MEM_EACH=1 paged_bench ...` prints after each query the resident size,
`heap.in_use`, `heap.free`, the arenas and what the query allocated. On Windows the same
questions go to Windows Performance Recorder's heap profile (`wpr -start Heap`), run as
administrator.

### Counting allocator tests

`testkit::alloc::Counting` is a global allocator over the system's with atomic counters of the
bytes held now and at the peak, allocations and bytes allocated, and `measure(f)`, which says
what `f` allocated at its peak and what it left behind. A test binary installs it with
`#[global_allocator]`, so each crate keeps such tests in one file of its own,
`tests/alloc_budget.rs`, whose counters are its process's alone:

- `crates/engine/tests/alloc_budget.rs`: name, filtered and sorted queries on a generated
  index, each run as the window runs it (a handle, 30 rows, the count, the type-tab counts),
  measured on its second run so that tables built on first use are not taken for scratch. Each
  must hold nothing once it returns, and stay under a budget of bytes per entry plus a fixed
  part. The same index with its rows on disk runs queries from a cold cache, where the bytes and
  allocations are bounded per page read. A fetch of 128 rows makes at most 4 allocations a row.
- `crates/index-core/tests/alloc_budget.rs`: a merge of 1% changes against the base it rewrites,
  a merge of 16 segments two at a time, and `Snapshot::write_path`, which once its buffers have
  grown writes every path with no allocation.

They run at 100k entries in the fast tier and at 1M at the gate (`testkit::scaled`), in a few
seconds:

```
cargo test -p engine --test alloc_budget
cargo test -p index-core --test alloc_budget
```

The budgets are the measured peaks with about 1.5x headroom; the numbers are in the files. A
query's scratch is at most about 2.7 bytes an entry, briefly, and nothing after it returns. When
a test fails after a change, ask whether the new scratch is needed, and whether it should be
charged to the Budget.

## Rules for new code

- **Reuse what a loop fills.** A buffer filled per item (a page, a block, a run) lives outside
  the loop: on the worker, the lane or the scan, cleared and refilled, not allocated per item.
  On a hot path, offer a visitor (`for_range`) rather than return an owned list (`Cow::Owned`).
- **Recycle objects a cache drops.** Fixed-size objects that a cache evicts (frames, decoded
  pages) are refilled when no one else holds them (`Arc::get_mut`), not freed and allocated.
- **Cap what is kept.** A pool of spares has a fixed cap (`SPARE_FRAMES`); a per-thread buffer
  is bounded by the largest item it holds. A per-thread spare outlives the index it came from,
  so it is refilled only when it is within the bound of the index it is refilled for (a decoded
  page grown by another index's larger pages is dropped instead).
- **Size to the window.** The best `k` of many candidates go in a heap of `k`, never in a list of
  every candidate.
- **Do not build a form that is converted at once.** Build the packed form directly when the
  result may be packed; build plain only when it will stay plain.
- **Charge what outlives a query.** Memory kept from one query to the next is charged to the
  Budget: spares under `scratch`, read buffers under `io`. A query's own scratch is checked by
  `tests/alloc_budget.rs`.
- **Mind which thread allocates.** With glibc, memory freed by a thread's work stays in that
  thread's arena (up to 8 per core), so allocation spread over many threads (the 32 I/O
  workers, a scan's helpers) multiplies what is kept. The Windows heap is one heap for the
  process, so this rule is for glibc; the others hold everywhere.

## The allocator

On Linux with glibc, `engine::tune_allocator` (`crates/engine/src/trim.rs`), which the app and
the command line call first thing, sets:

- `M_MMAP_THRESHOLD` to 1 MiB, so that every larger block has its own mapping, returned to the
  system when it is freed;
- `M_ARENA_MAX` to 4, in place of glibc's 8 per core. Each arena keeps what is freed in it. Two
  hold no less, and make a walk's threads queue on the arenas' locks (a first index of 2M entries
  took 7.1 s against 6.0 s);
- an idle trim: a `dizzy-trim` thread calls `malloc_trim(0)` once searches have been quiet for a
  second and the process's private bytes grew by 16 MB since the last trim, or when code that
  let go of much asks for one (`engine::ask_for_trim`).

At 20M entries with a 450 MiB limit (a Budget of 324 MB), the process held 581 MB after a burst of
queries with glibc's defaults and 347 MB with these. Windows keeps its process heap and Android
its own allocator; nothing is set there.

### Other allocators

Measured in December 2026 on 4 cores at 5M and 20M entries, against glibc as set above:

- **jemalloc** (two arenas, one second of decay, a background thread) and **mimalloc 3** (purging
  early) came within 30 to 45 MB of it after queries, and held 100 MB or more over it after a
  merge until they purged. Neither was faster at queries. mimalloc has no thread of its own, so an
  idle process gives nothing back.
- **snmalloc** and **rpmalloc** held two to three times the Budget.
- Instruction counts differed by 0 to 4%, and no scenario is bound by allocation.

So glibc stays on Linux. On Windows the comparison (the process heap, the Segment Heap that a
program opts into through its manifest, and mimalloc) has not been run; jemalloc does not
support MSVC.

The `mimalloc` feature makes mimalloc the global allocator of the engine's and index-core's
examples, `cli` and `ui`; the examples also have `jemalloc`. Use one at a time, in a target
directory of its own:

```
CARGO_TARGET_DIR=target/mi cargo build --profile gate -p engine --features mimalloc --example paged_bench --example perf
```

Compare `mem.*.rss`, `mem.*.commit` and `heap.from_os`. mimalloc does not count bytes in use in a
release build, so it has no `heap.in_use`.

### The knobs

- **glibc:** `GLIBC_TUNABLES`, for example
  `glibc.malloc.arena_max=N:glibc.malloc.trim_threshold=B:glibc.malloc.mmap_threshold=B`. A
  tunable that is set wins over `tune_allocator`. `BENCH_MALLOC=default` makes `paged_bench`,
  `perf crawl`, `perf memory`, `nas_store` and `merge_bench` skip the app's settings (the first
  and third then start no idle trim either); `tiny_bench`, `hdd_bench` and `perf first-index`
  ignore it.
- **jemalloc:** `_RJEM_MALLOC_CONF`, for example
  `narenas:2,dirty_decay_ms:1000,muzzy_decay_ms:1000,background_thread:true`.
- **mimalloc:** `MIMALLOC_PURGE_DELAY` (ms; 0 purges at once), `MIMALLOC_ARENA_EAGER_COMMIT`,
  `MIMALLOC_PURGE_DECOMMITS`, `MIMALLOC_ARENA_RESERVE`, `MIMALLOC_SHOW_STATS=1`.

### Windows

Rust's allocator there is `HeapAlloc` on the process heap: small blocks go to the Low
Fragmentation Heap, blocks of about 1 MB and up to `VirtualAlloc` and back to the system when
freed. `testkit::bench::trim` calls `HeapCompact`, so `mem.trimmed` against `mem.idle` says what
an idle compaction would give back. `mem.*.commit` is private bytes, the number Task Manager
shows.

A loop for an A/B on Windows, each run a fresh process, alternating:

```
$t = "$env:TEMP\ab"; New-Item -ItemType Directory -Force $t | Out-Null
foreach ($i in 1..3) { foreach ($arm in 'a', 'b') {
  & ".\paged_bench-$arm.exe" work\store auto 450 | Set-Content -Encoding ascii "$t\$arm-$i.txt"
  Start-Sleep 10
} }
python scripts\bench_runs.py --range --merge (Get-ChildItem "$t\a-*.txt").FullName
python scripts\bench_runs.py --range --merge (Get-ChildItem "$t\b-*.txt").FullName
```

## Following changes for long

`cargo run --profile gate -p ingest --example soak -- [churn|stuck|waiting]` follows changes on the
disk for a while and prints what the heap holds. What a change leaves behind must not add up:

- **`churn`** makes and deletes whole trees, as builds do. A folder's ID is never given again, so
  the tables by folder ID (`tree.rs`, `listed.rs`, `sizes.rs`) let go of the chunks in which no
  folder is left, at every merge. With `FOLDERS=15000 ROUNDS=14` the heap stays at 8 MB; it grew
  from 8 to 12 MB, about 19 bytes for every folder ever made, while the chunks were kept.
- **`stuck`** holds the watcher while a program writes one file 250,000 times. Repeated events are
  kept once (`watch/inbox.rs`): 3 MB, where a queue of them all took 137 MB.
- **`waiting`** writes a file in each of 4,000 folders over and over: the CPU time for each event,
  6 µs on one cloud core (13 µs while every event went through all the folders waiting).

## A memory cap for paging tests

`scripts/memlimit.py` runs one command under an operating-system cap. Without options it is the
gate's oracle (going over kills the command); for a paging test:

```
python scripts/memlimit.py --limit 650M --stat -- target/gate/examples/paged_bench work/store auto 450
```

- **Linux:** a child memory cgroup with the cap. `--stat` prints, on stderr, the cgroup's peak and
  its `memory.stat` at the end: anonymous and file pages, refaults (pages read back after the
  kernel dropped them) and major faults. Under the cap the kernel first drops the command's file
  pages, so later reads of them go to the disk: that is real paging of the store's files, for
  this process only. Anonymous memory (the heap) can only go to swap; without swap the command is
  killed when that is all that is left, so set the cap above the heap, and above what opening the
  store peaks at. `--swap` allows swap in the cgroup, where the machine has some.
- **cgroup v2 only:** `--high` sets `memory.high` instead of `memory.max`: above it the kernel
  reclaims and slows the command, and never kills it. On cgroup v1 the script refuses.
- **Windows:** `--working-set` caps the working set with a job object. It is a soft-fault test:
  pages over the cap go to the standby list and fault back from memory, never from the pagefile.
  Real pagefile reads need memory pressure on the whole machine, which pages out other programs
  too; no script here does that. Without `--working-set` the Windows run caps commit instead (an
  allocation over it fails).
