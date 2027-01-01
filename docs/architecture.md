# How the parts fit together

One process, one saved index, no service. This page follows a file name from the disk to the screen
and says where in the code each step lives. [The algorithms](algorithms.md) explains how the hard
steps are done, and [the crates](../CONTRIBUTING.md#layout) are listed with what each is for. The
comment at the top of each file named here has the detail.

![From the disk to the screen: the first walk fills a first index and a watcher feeds a writer; both make snapshots, which every search reads](images/how/overview.svg)

Two paths lead from the disk to a **snapshot**, which is one state of the index that never changes
once made. The first walk builds one from nothing, in bulk. From then on a watcher says which
folders changed, and one writer thread makes the next snapshot from the last. Every search reads
one snapshot from start to end, so its rows and its count always agree, and it never waits for the
writer.

## The index

An index covers every root as one tree (`C:\Users` is `C:`, then `Users`). A snapshot
(`index-core/src/snapshot.rs`) is a **base** and what changed since it was made. The base is large
and slow to make; the changes are small and quick to add to.

![What a snapshot holds: names, segments of rows and the order map, and beside them the new rows, deleted rows, new names and counts since](images/how/snapshot.svg)

**Names** (`index-names`). Each distinct name is stored once, in a dictionary sorted by its
lower-cased bytes, so a name's number is also its rank. Beside it:

- *signatures*: for each 3- and 4-byte sequence, which 4 KiB windows of the dictionary hold it. Most
  windows are never read.
- *count tables*: how many entries hold each 1-, 2- and 3-byte sequence, so the count for a short
  query needs no scan.
- *extensions*, and a small second dictionary of the names whose Unicode folding differs from their
  ASCII one.

**Entries** (`base.rs`). One row a file or folder, grouped by folder in depth-first order and cut
into segments of about a million rows. A segment has its folder table, its columns (name, size,
time and any optional attributes, each compressed by blocks) and a list from each name to its rows
(`postings.rs`). Nothing in a segment refers to a row of another, so one can be replaced alone.

**Tree order** (`tree.rs`). A folder keeps its ID for life. The order map says in which order the
stretches of folders come, so moving a folder with a million files under it edits a few pieces and
touches no row.

**Changes** (`delta.rs`). New rows go in small sorted runs, deleted ones are marked in bitmaps, new
names go in a list that every query scans in full, and the counts are kept exact.

## Writing

One thread owns the writer (`writer.rs`, `thread.rs`). It applies what has queued up and publishes
a new snapshot, at most once every 50 ms. Everything in a snapshot is held in shared chunks, so
publishing copies only the chunks that changed.

![Three snapshots over time: a search that began on the first keeps it alive until the search ends](images/how/publish.svg)

Readers take the current snapshot from a lock-free cell (`index-cell`). A search never waits for
the writer, and the writer never waits for a search, except that a merge gives readers up to two
seconds to let go of the old segments.

Changes pile up beside the base, and every search has to look at them, so now and then they are
worked into it:

- **Merge** (`merge.rs`): when about 30,000 rows have changed, the segments they touch are written
  again, two at a time, so a merge never holds a second index in memory.
- **Dictionary rewrite**: when the new names reach a sixteenth of the dictionary, the base is built
  afresh. Every name's number changes, so this is kept rare.

## Queries

`engine/src/query.rs` parses the text; its opening comment specifies the language. Then
`index-core/src/rows/` finds the names that match and goes from names to rows one of two ways:
*walk* the rows of the scope and test each one's name, or *expand* each matching name through the
name lists. `rows/plan.rs` weighs the two. Both stop as soon as the rows on screen are known
([how](algorithms.md#from-names-to-rows)).

Every shortcut can be switched off (`RowOptions`), which leaves a plain version that visits every
row. The tests compare the two on generated trees; [harness.md](verification/harness.md) has the
rest of that story.

On top of the index the engine adds the top hits ([usage ranking](design/usage-ranking.md)), close
matches, the second keyboard layout ([two layouts](design/two-layouts.md)) and
[search inside files](design/search-inside-files.md).

## The saved index and memory

`index-core/src/store/` keeps the index on disk: a manifest, a file for the names, one for each
segment, one for the changes, and a log. Each batch is written to the log before its snapshot is
published. Starting reads the files back and replays the log. A file that fails its checksums is
never trusted: the index is built again.

How much of it is in memory depends on the limit and the layout chosen (`engine/src/limit.rs`):

| Layout | In memory |
|---|---|
| Full | everything |
| Packed | everything, bit-packed: about a third smaller |
| Rows on disk | names and folders; rows are read through a page cache of fixed size (`pager.rs`) |
| Tiny | almost nothing: a file of its own format, read a page at a time (`tiny/`), after plocate |
| Auto | whichever of these fits the limit |

An index on a hard drive is held in memory unless "Rows on disk" is chosen, since a search that has
to seek there takes up to about a second. One on a network drive always is (`Engine::slow_drive`):
the drive may go at any time, and a page that cannot be read counts as damage.

## Reading the disk

`ingest` fills the index and keeps it current, without administrator rights.

- **The first walk** (`walk/`) lists every folder once, on several threads. Its entries go to a
  `FirstIndex` (`index-core/src/first.rs`), which builds the base whole. Doing the same through the
  writer took fourteen times as long. Searches work on partial snapshots meanwhile, and a large
  tree spills to disk.
- **Changes** (`watch/`). An event never says what a folder holds now, only that something
  happened. So each one becomes "list this folder again", and a listing is applied as "this folder
  holds exactly this". Events may come late, twice or merged, and a lost one is repaired by listing
  more. What the program itself deleted does not wait for that: the watcher is told
  (`Engine::gone`), sees that it is off the disk, and takes it out.
  Events that wait, as behind a long walk, are kept once each, and beyond 262,144 different ones
  they count as lost (`watch/inbox.rs`), so what waits stays small however long the wait. What the
  watcher remembers of a folder goes when the folder does.
- **Restarts** (`journal.rs`). On NTFS the change journal names the folders that changed while the
  app was closed, and only those are listed. Elsewhere the folders are walked again, behind an
  index that already answers. Shares wait until the drives are done (next point).
- **Shares after a restart** (`watch/checks.rs`). No share keeps a record of changes, so each is
  checked, one at a time, by the watcher. The index keeps when each share folder was last listed,
  and the check lists only folders whose own time moved since, and those that hold folders. What
  it finds is applied every 20 seconds, so a check cut short goes on from there at the next
  start. A folder that failed, or a share that was offline, has no time and is tried again without
  the rest being read again. A file written in place does not move its folder's time: a folder the
  watcher hears of while its share waits has its kept time forgotten, and all of the share where
  events were lost. On Linux none of a share's can be: its folders are polled, not heard of.
  - Everything is listed when the last full listing is too old (14 days with the default
    settings), was made under other settings, or was never recorded. The tiny layout records none,
    so it always lists everything. The status panel says which it was.
  - After a break of up to 5 minutes (`SHORT_BREAK`) the shares are not checked at all: at a
    clean shutdown the engine leaves a note beside the index (`engine/src/left_off.rs`) of the
    shares that were up to date and the folders still to be listed, and only those folders are
    listed. A file changed there by another computer in that gap shows at the next rescan. After a
    longer break the note only adds its folders to the check. On Linux a share is walked in any
    case, since its folders are watched or polled one by one.
- **Shares** (`net.rs`, `smb.rs`, `smbwalk`). Many listings in flight, fewer when the server
  pushes back; what an unreachable server held stays in the index. On Windows our own client lists
  them, and hands over to Windows' client by itself where a server drops it, goes silent or fails
  its requests (`smbwalk::Servers`), then tries again later.
- **One reading of a share for several computers** (`shared.rs`, `watch/sharing.rs`), when the
  person turns it on. Whoever read a share writes what its index holds of it, packed, into
  `.dizzy-spell-shared` on the share. A walk of the share on another computer takes its listings
  from that file, as it does from an NTFS drive's own table (`table.rs`), so its rules, and what it
  sends to the index, are those of any walk; a folder the file does not vouch for is listed from
  the disk. Every walk of a whole share but the first asks before it uses the file: it puts an
  empty file there, which the writer of the listing hears of, takes away, and answers once its
  index is up to date. On Linux it looks for questions every 10 seconds, and its answer is as new
  as its last polling round.
  - Nothing is written while nobody asks, so an idle NAS sleeps, and no computer's clock decides
    what is newer. A computer that is asleep or gone does not answer, and whoever asked reads the
    share and becomes the writer.
  - Each computer notes beside its own index where it wrote (`shared-on`), so that a listing is taken
    away once the setting is off, also by a later run.
  - The files' names carry a hash of the system and the settings that decide what a walk finds.
    Computers that differ in those keep separate listings.
  - What is read from the share is taken to be hostile: sizes are bounded before memory is given,
    and a folder with a name that is more than a name (`..`, a separator) is not taken from it. At
    worst the index shows files that are not there.
- **With administrator rights**, when the person asks for it, a short-lived helper reads an NTFS
  drive's own table of files (`admin/`, `mft`).

[What is indexed](design/what-is-indexed.md) covers which folders are left out and why.

## The programs

`engine` is the one interface to all this. `appcore` holds what a search window does without
naming a toolkit: the desktop window (`ui`, Iced), the Android app and the terminal interface
(`cli/src/tui`) share it. Files are only ever decoded, for `content:` or a preview, by bounded
readers, and for `content:` in helper processes that may crash without harm.

**What the index is doing** is said in several places: the bottom bars, the status panel, Settings,
the empty list, the terminal. The engine tells it as `Status`, whose `Progress` has a count of
entries only while folders are listed and never a 0, and `appcore::status` and `appcore::pace` make
all the words. The rule there is that a number is shown only when it says something. What is not
known, not begun or does not apply is said in words or left out. A test in the window
(`crates/ui/src/view/numbers.rs`) draws every state on every one of its surfaces and fails on a 0,
a dash or a gap where a number should be; a new state or surface goes in its lists.

What is told of a walk cannot go backwards or be left standing, whichever path builds the index and in
whatever order things happen. Every status passes `Status::then`, which looks only at the one before
and the next, so a test of every pair proves it for every sequence. A walk is told of only while a
`Job` is held, whose end, also by a panic, leaves a final status. A path that breaks either fails any
test that runs it. Two kinds of test cover the rest. `engine/src/tests/progress.rs` takes every
layout through everything that builds or updates the index, and requires each to say how far it is: a
new layout or operation goes there. The place counts, the rate and the window
(`no_order_of_...` in `appcore` and `ui`) go through every order of what can happen to them, up to a
length. The whole engine is not proven: its threads, the disk and the operating system are too much
for a prover, which is why the deciding parts are small and separate.

While the window's process runs, the shell's `dz` takes its answer from there rather than from the
saved index (`appcore/src/running.rs`). It asks over the socket or pipe by which a second start of
the window reaches the first, which only the same user can open.

## Settled questions

Each of these was weighed once. Open an issue before a pull request that changes one.

- **The window uses Iced.** egui, Xilem and Slint were weighed and turned down.
- **Each computer has its own index, also of a share they all use.** One index on the share that all
  of them search was turned down: each search would read it over the network or hold a second
  index beside the computer's own, and its writer would be one computer that may be asleep. They
  share the reading of the share instead.
- **No service and no required administrator rights.** Raising Linux's watch limit or enlarging the
  NTFS journal happens only when the person presses the button for it.
- **Usage history stays on the machine**, in the app's own `usage.tsv`. It is never synced.
- **`ps:`, `kill:`, `settings:`, `=` and `>` are fixed**, so help and saved searches mean the same everywhere.
- **Programs and AI agents use the `dizzy` command line.** There is no separate server for them.
