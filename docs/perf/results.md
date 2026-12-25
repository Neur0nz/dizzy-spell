# The results, and how to read them

What a search costs, how that grows with the disk, and what the clever parts are worth. Every number
here can be measured again with the commands at the end.

**The machine:** a cloud server with four cores of a 2.1 GHz Intel Xeon and 16 GB of memory, slower
on a single search than most desktops. **The files:** the tree of a Linux system's `/usr`, copied up
to the size asked for, with half the file names changed in each copy so that the list of different
names keeps growing as it does on a real disk. Times are the middle of three runs.

## How long until the first rows

This is what a person waits for on each key: the search, and the first 200 rows with their paths.

![Bars of the time to the first rows at 20 million entries: name searches under 1 ms, size:>10mb 2.6 ms, dm:2025 6.6 ms, sorted by size 20.5 and 24.1 ms](../images/how/search-times.svg)

A word is found in well under a millisecond among 20 million entries, and a filter by size or date
in a few. The slowest are lists sorted by size: every block of sizes has to be passed at least by its
greatest value, and at this scale that takes a little more than a frame. Up to about 13 million
entries it fits in one.

## How it grows

A hundred times as many files makes a search for a word about four times as slow, because most of the
names are never looked at.

| Entries | `con`, first rows | `con`, exact count | Everything, largest first | In memory | Opening the saved index |
|---|---|---|---|---|---|
| 200,000 | 0.14 ms | 0.003 ms | 1.1 ms | 9 MB | 5 ms |
| 1&nbsp;million | 0.16 ms | 0.006 ms | 2.3 ms | 32 MB | 27 ms |
| 5&nbsp;million | 0.25 ms | 0.009 ms | 6.5 ms | 155 MB | 97 ms |
| 10&nbsp;million | 0.36 ms | 0.014 ms | 12 ms | 312 MB | 202 ms |
| 20&nbsp;million | 0.57 ms | 0.019 ms | 24 ms | 637 MB | 431 ms |

"In memory" is the index itself, in the Full layout: about 32 bytes an entry, name included.
A tree with fewer different names takes less: about 415 MB for 20 million entries like those of a
Windows disk.

## What the shortcuts are worth

[The algorithms](../algorithms.md) are mostly ways of not doing work. Each has a switch, so their worth
can be measured: the same search, over the same 2.3 million entries, with every one of them off.

![Pairs of bars, as shipped and with every shortcut off: 0.002 against 112 ms for “config”, 5.1 against 198 ms for “e” newest first](../images/how/shortcuts.svg)

`config` in name order goes from 112 ms to 0.002 ms, since it stops at the fiftieth match. `e` sorted by
date gains the least: more than half of all entries match, and any of them could be the newest. Both
ways gave the same rows for all 123 searches compared.

## What it holds in memory

![Memory by part at 20 million entries: names 254 MB in both layouts, lists 135 or 82 MB, folders 67 or 21 MB](../images/how/memory.svg)

Names are the largest part, and the one read on every key. The Packed layout stores numbers in just the
bits they need and takes 498 MB here instead of 637. The other layouts keep less in memory and read
the rest from the disk when a search needs it. Measured on the same 20 million entries, right after
the system's file cache was emptied:

| Layout | Process memory | `config`, first rows | Disk reads for it |
|---|---|---|---|
| Rows on disk, 450 MB allowed | 346 MB once open, 418 MB after many searches | 1.7 ms | 50 pages of 4 KiB |
| Tiny | 4 MB once open, 37 MB after many searches | 1.4 ms | 69 pages |

The server's disk is a fast one. On a hard drive the same reads would take far longer, which is why
an index there is kept in memory unless you choose otherwise.

## Making it

| Step, at 20 million entries | Time |
|---|---|
| Building the index from a finished list of entries | 4.7 s |
| Saving it | 1.3 s |
| Opening it again | 0.43 s |
| Making 200,000 changes searchable | 0.8 s |
| Merging them into the base | 1.0 s |

Listing the disk takes longer than all of these and depends on the disk:
[the least time a walk can take](floors.md) has the figures.

## Three kinds of measurement

Time on a clock is what matters and is also the least steady measure: two runs of the same program can
differ by half on a busy machine. So the project uses three, each for what it is good at.

| Measure | What it is good for | Where it runs |
|---|---|---|
| **Instructions counted** | Steady to a fraction of a percent, so a pull request that makes a search do more work fails its check. It says nothing about waiting for memory or a disk. | every pull request that touches the index |
| **Disk reads, on a simulated disk** | Shows how many pages a search reads and what they would cost on a hard drive or an SSD, the same on every machine. | every pull request that touches the index |
| **Time and memory, for real** | The numbers on this page. Compared only with other runs on the same machine, several each, taking turns. | by hand, before a release and when a change is about speed |

[Measuring speed and memory](README.md) has every tool and how to compare two builds fairly.

## Measure it yourself

```
export CARGO_PROFILE_GATE_INCREMENTAL=false
cargo build --profile gate -p engine --example perf --example paged_bench --example tiny_bench
mkdir -p work
target/gate/examples/perf freeze /usr work/usr.src            # any folder with many files
target/gate/examples/perf core work/usr.src 20000000          # first rows, growth, memory, making it
PERF_PACKED=1 target/gate/examples/perf core work/usr.src 20000000
target/gate/examples/perf save work/usr.src 20000000 work
target/gate/examples/paged_bench work/store disk 450          # rows on disk
target/gate/examples/tiny_bench work/store config             # the Tiny layout
```

The run at 20 million entries needs about 3 GB of memory. For the shortcuts, give `rows_bench` a file
with one file name on each line:

```
cargo build --profile gate -p index-core --example rows_bench
target/gate/examples/rows_bench names.txt --all-off
```

The charts are drawn from [results.json](results.json) by `scripts/diagrams.py`.
