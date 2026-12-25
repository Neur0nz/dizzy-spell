# Floors: the least time a walk, a restart and a NAS walk can take

A floor here is a lower bound: no program that uses only what the system gives an
unprivileged process could do the same job faster on the same machine. The fastest program we
have found
(`crates/ingest/examples/floorwalk.rs`) bounds the floor from above, not below.
Each floor below is therefore built from costs that any such program must pay, measured with
everything else taken away. The target is to stay within 20% of it at 15M entries, for
every index layout (`auto`, `full`, `packed`, `rows_on_disk`, `tiny`), on Windows without
admin rights, on Linux, and over a share.

## Why every folder costs an open, a query and a close

**Windows (NTFS, no admin).** Without admin rights, a process lists a folder only by opening
it (`NtCreateFile`, IRP_MJ_CREATE), asking for its entries (`NtQueryDirectoryFile`,
IRP_MJ_DIRECTORY_CONTROL, at least once), and closing it. Every API that lists more than one
folder at a time works on the volume: `FSCTL_ENUM_USN_DATA`, `FSCTL_QUERY_FILE_LAYOUT`,
`FSCTL_GET_NTFS_FILE_RECORD`, and reading the volume itself. All of them need admin rights.
The change journal
(`FSCTL_READ_UNPRIVILEGED_USN_JOURNAL`) is readable without rights, but it gives changes,
not a listing. Opening a folder by its file ID instead of by name, or relative to its
parent's handle instead of by full path, are different ways of making the same open, so the
bound takes the cheapest of them.

**Linux.** A folder costs `openat`, then `getdents64` until it returns 0 (at least two
calls), then `close`, and each entry costs one `statx`, because `getdents64` gives neither
size nor dates. A watched walk adds one `inotify_add_watch` per folder. None of the bulk
alternatives works without privileges: `open_by_handle_at` needs CAP_DAC_READ_SEARCH,
fanotify filesystem marks and btrfs tree search need CAP_SYS_ADMIN, and io_uring has
`statx`, `openat` and `close` but no `getdents` upstream (and its `statx` runs on worker
threads).

## The bounds

- **Walk, cached.** Let `c_P` be the least cost of one folder's open, queries and close when
  `P` threads make these calls at once on disjoint folders, with every folder known in
  advance (no discovery, no sharing of work, nothing kept). Then no walk of `F` folders on
  `P` threads can take less than `F x c_P / P`, and the floor is the least of that over `P`
  and over the ways of opening. Linux adds `statx` per entry (and the watch per folder) to
  `c_P`. More threads than logical CPUs do not lower it: the calls compute and do not wait.
- **Walk, cold.** At least the cached floor, and at least the bytes the file system has to
  read (folder records and index blocks), divided by the disk's best read rate at any queue
  depth. A cold walk on Windows can only be measured after a reboot, since emptying the cache
  needs admin rights.
- **First index, per layout.** The larger of the walk floor and the time to write the
  layout's store at the disk's measured write rate. The two can overlap, so the floor is
  their maximum, not their sum.
- **Restart, journal holds the mark (Windows).** The larger of reading the journal records
  since the mark (a bare `FSCTL_READ_UNPRIVILEGED_USN_JOURNAL` loop) and reading what the
  layout needs before it can answer: the whole store for `full` and `packed`, names and
  folders for `rows_on_disk`, a few header pages for `tiny`. Folders the journal names are
  listed again, at `c_P` each.
- **Restart that has to walk** (Linux always, and Windows when the journal lost the mark).
  The larger of the walk floor and the layout's load.
- **Share.** The server lists each folder too, so the walk floor of the shared folder on the
  server is a floor of the share walk. The others are the bytes on the link divided by its
  rate, the round trips divided by the requests the server lets the client keep in flight
  (its credits) times the round trip time, and the client's own work. Over `\\localhost`,
  client and server share the same cores and there is no network delay, so a loopback run
  proves nothing about a real NAS.

## Measuring

- **Walks.** `floorwalk <folder> <variant> <threads>...` runs the bare walks, each a different way of
  opening and listing; ingest's `walkbench` and `watchwalk` examples run the app's own.
- **Each layout.** `PROFILE=<layout> vs_plocate build <folder> <dir>/store`, then `vs_plocate query`,
  which restarts on the saved index and catches up: once with no changes, once after about 1,000.
  Give each layout its own parent folder for the store, since the memory settings sit beside it.
- **Journal (Windows).** Create and delete enough empty files outside the tree to write more than the
  journal's `MaximumSize`, and the next restart has to walk.
- **Share.** The walk bound on the server is the bound for the share. Run `floorwalk` with
  `find-large` and `nt-rel` over the share's path, then `walkbench`, also with `SHARE_REL=1` and
  `SMB_CONNS=1` and `4`.
- On Linux raise `fs.inotify.max_user_watches` above the number of folders first.
