# faultfs: read faults and a slow disk through FUSE

`crates/faultfs` is a small FUSE file system for tests (Linux only). It passes a real
directory through, and every read of a file under it can be made to fail, come back short or
corrupt, stall, or come from another file, by rules per file and byte range. It can also put
a slow device under every read, not only the pager's.

It does what an in-process model cannot. `SIM_US` slows only the pager's reads (see
[benches.md](benches.md)); a mount slows opening, `Folder::read`, the tiny file's sort runs and
anything else that reads a file, and it can fail one exact page, which is how `Pager::damaged` is
tested. (The handle nonce check, `PagedFile::fresh_handle`, guards a handle opened anew by name,
which only Windows does, so a mount cannot reach that check.) `scripts/slowdisk.sh` (dm-dust and
dm-delay) does the block-layer version where the kernel has device-mapper.

The crate is a workspace member outside `default-members`, and on other systems its library
and binary are empty, so a bare `cargo build` or `cargo test` and the Windows build never
compile it or `fuser`.

## By hand

```
cargo build --profile gate -p faultfs --bin faultfs
mkdir -p /mnt/faulty
target/gate/faultfs mount work /mnt/faulty --rules rules.txt      # work/store is now /mnt/faulty/store
target/gate/examples/paged_bench /mnt/faulty/store disk 450
```

`faultfs mount <source dir> <mount point> [options]` stays in the foreground; Ctrl-C (or
SIGTERM, or `umount /mnt/faulty` from elsewhere) unmounts it and prints its counts. SIGHUP
reads the rules file again, so faults can be switched on in the middle of a run. It needs
root (it mounts directly) or `fusermount3` on the path.

| Option | Meaning |
|---|---|
| `--rules FILE`, `--rule 'RULE'` | fault rules (below), from a file or one at a time |
| `--device SPEC` | a slow disk under every read, written as for `DISK_MODEL` ([device-model.md](device-model.md)): `sata-ssd`, `hdd`, `nas,lat_us=1000`, `qd=32,lat_us=200` |
| `--threads N` | threads that serve requests, each with its own FUSE channel (default 32): the most reads in flight |
| `--read-only` | refuse every change; by default writes pass through to the source |
| `--no-direct-io` | let the kernel's page cache keep the mount's pages (then a cached read never reaches faultfs) |

`faultfs bench <file> [--threads N] [--reads N] [--block N] [--direct]` times random aligned
reads of a file and prints the latency percentiles and the rate: run it on a file and on the
same file through a mount to see what the mount adds.

## Fault rules

One rule per line (`#` starts a comment):

```
<file>[@<range>] <fault> [after=<n>] [times=<n>]
```

- `<file>`: a glob (`*`, `?`) matched against the file's name and its path below the mount.
- `<range>`: the bytes the rule covers; a read that overlaps them is hit. `A-B` (B not
  included), `A+N`, or `A-` to the end; numbers take `k`, `m`, `g` (KiB, MiB, GiB) or `0x`.
  Without a range, the whole file.
- `<fault>`:

| Fault | What the read does |
|---|---|
| `eio` | fails with EIO |
| `short=<n>` | returns at most n bytes; the caller may ask again for the rest |
| `eof` | the file seems to end where the range starts: returns the bytes before it, or none |
| `stall=<ms>` | waits that long, then is served |
| `flip[=<byte>]` | the bytes inside the range come back XORed with the byte (default 0xff) |
| `replace=<path>` | from this read on, the file holds the bytes of `<path>`, for handles already open too (as a file replaced on a network share); its inode generation goes up. Fires once |

- `after=<n>` lets the first n reads that hit the rule through; `times=<n>` then acts on at
  most n reads.

```
seg-*@8k+4k eio                      # the third page of every segment file fails
tiny@4096- flip=0x5a                 # every page of the tiny file past the header is corrupt
names-* stall=2000 after=10 times=1  # the 11th read of the names file waits 2 s
store/seg-0000000000000000.dz replace=/tmp/other/seg-0000000000000000.dz after=4
```

The source is never changed by a rule. From Rust, `Mount::set_rules`, `Mount::replace`,
`Mount::set_device`, `Mount::trace` (every read as path, offset, length) and `Mount::stats`
do the same while mounted.

## From tests

```rust
let Some(m) = faultfs::mount_for_test(&src, faultfs::Options::default()) else { return };
let (store, snap) = Store::open(&m.path().join("store"), ID, opt)?;
m.set_rules(vec![Rule::new("seg-*", Fault::Eio).range(8192, 12288)]);
```

`Mount::new` mounts over a fresh temporary directory and unmounts it on drop.
`mount_for_test` prints `SKIPPED: faultfs cannot mount here (...)` and returns `None` where
`/dev/fuse` is missing or cannot be opened, or mounting is not allowed; with
`FAULTFS_REQUIRE=1` (as the gate sets it) it panics instead.

The tests (`cargo test -p faultfs`, `scripts/check.py gate` step `faultfs`):

| Test | Checks |
|---|---|
| `store_faults` | a saved index of 40k entries opened with its rows on disk through the mount: EIO on one traced segment page, a flipped page, a file that ends early, and segments replaced while open by another index's all mark the pager damaged, and every query (8 queries x 3 orders, first screen, count, type counts) finishes; reads cut to 1000 bytes, a replace by equal bytes, and another index's files renamed over the open store's give the same answers as the source, undamaged |
| `passthrough` | a handle reads the file it opened after its name is removed or another file is renamed over it, as on a real file system |
| `engine_rebuild` | the engine's save folder on the mount, rows on disk: flipped segment pages mark the pager damaged during a search; the next search starts a rebuild, which writes new segment files through the mount; the next start opens them undamaged |
| `tiny_faults` | a tiny file through a 1 MiB cache: EIO and flipped pages mark it damaged, short reads change nothing; a query stopped while every read stalls 100 ms returns after the reads it makes before it looks at its watch |

## Slow disk

The device model is the one index-core's pager can put under its reads, with the same presets
([device-model.md](device-model.md)): slots, a latency or a seek, then the transfer on one
link that all reads share. Here it always sleeps, whatever the spec says of `virtual`. Reads
reach faultfs because files are opened `direct_io`; they overlap because 32 threads (by
default) serve the mount, each on its own cloned FUSE channel.

### What the mount adds to a read

A read through the mount costs about 30 to 45 us more than the model says (one round trip through
/dev/fuse and a `pread` of the source), so read a model's latency as "model + ~40 us". On 4 cores the
mount tops out near 46k reads/s with 32 serving threads, and the process stays under 9 MB.
`faultfs bench` measures it on your machine.

The pager reads in batches, so with no model the mount costs `paged_bench` nothing measurable, and
with a model that matches `SIM_US=200` the pager's own sections agree within 5 to 16%. Opening is
where they differ: `SIM_US` never covers it, because `Store::open` reads its files through plain
handles.

## Limits

- Linux only: it needs `/dev/fuse`, and root or `fusermount3`. Windows would need WinFsp
  (or Dokany) and a second implementation.
- It fakes the file system, not the device: the source's own page cache still serves the
  bytes, so the time a read takes is the model's plus the floor above, never the real disk's.
- `direct_io` means no page cache over the mount at all, for reads the app would have had
  cached too; that is the point for timing, but it is not how the app runs on a real disk
  with buffered handles. A shared `mmap` of a file on the mount fails with ENODEV (a private
  one works); nothing in the store maps its files.
- Each read costs about 40 us more than the device model says (the floor above), and on a
  busy 4-core box the mount tops out near 46k reads/s whatever the model.
- Attributes are never cached (TTL 0), so `stat` costs a round trip; reads do not.
- Faults apply to reads. Writes, renames and removals pass through to the source unchanged. A handle
  open on a file keeps reading that file after it is removed or renamed over.
- Locks (`flock`) are the kernel's local emulation: enough for the store's lock file within
  one machine.
