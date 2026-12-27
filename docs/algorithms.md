# The algorithms

Twenty million files, and a frame to answer in: 16.7 ms at 60 frames a second, on every key. This
page explains the ideas that make that possible, one at a time, in the order a search meets them.
[How the parts fit together](architecture.md) has the map, and [the results](perf/results.md) what
each idea is worth in milliseconds.

One rule holds everywhere: **a shortcut may change how long an answer takes, never the answer.**
Each shortcut of a search can be switched off, and the tests compare the fast path with a plain one
that looks at everything ([how](verification/harness.md)).

## Finding names

A disk repeats itself. The 20 million entries of our test tree have 6.7 million different names, so
each different name is stored once, in one long run of text sorted by its lower-cased letters. A
search looks through that run instead of through the files. It would still be 194 MB to read on
every key, so most of it is ruled out first.

### Skipping most of the names

The run is cut into stretches of 4 KiB. For every sequence of three letters, and every one of four,
the index keeps one bit per stretch: could this sequence start here? A search for `config` takes
the rows of bits for `con`, `onf`, `nfi`, `fig`, `conf`, `onfi` and `nfig` and combines them with
AND. Only the stretches still set are read.

![Seven rows of bits, one for each piece of the word “config”; only the 4 of 16 stretches set in every row are read](images/how/windows.svg)

To keep the table small, sequences share 4,096 rows for each length. Two that share a row make a
stretch look possible when it is not, which costs a needless read and never a missed name. A match
can run over the end of its stretch, so a stretch also records the sequences that start just past
its end. That a stretch with a match is never skipped is proved for all inputs, on the code that
ships.

In code: `index-names/src/signature.rs`.

### Finding each name once

Inside a stretch the search needs the *names* that match, not the places. A name can hold the word
twice and must be found once, and stopping at each match to look for the ends of its name would
break the pace.

The scan works on 64 bytes at a time and makes two 64-bit numbers. In `m`, a 1 marks each place
where the word starts. In `s`, a 1 marks each end of a name. One addition does the rest:

![The names app.conf, confirm.conf and icon.svg: adding the match starts to the letters makes a carry run to the end of each name that matched](images/how/carry.svg)

Adding a 1 to a row of ones makes a carry that runs until it meets a zero. In `not s` the letters
of a name are ones and its end is a zero, so the carry from a match runs to the end of that name
and stops there. A second match in the same name only joins a carry already running. What is left
at the ends is one mark for each name that matched, and this step has no branch and no loop. A
name that goes on into the next 64 bytes hands its carry over, as in long addition by hand.

The place of a mark also gives the name's number: how many names end before this block, plus the
marks of `s` below it. This rule too is proved for every possible input.

In code: `index-names/src/scan.rs`, with AVX2 where the processor has it.

### Counting without looking

The first letters typed match the most and are typed the fastest. For every sequence of one, two or
three letters the index holds the exact number of entries whose name has it, kept up to date with
every change. `co` shows its count without a scan.

In code: `index-names/src/counts.rs`.

## From names to rows

Matching names are not yet results. Each may belong to one file or to ten thousand, and the list on
screen has an order, perhaps a folder to stay in, perhaps a size or a date to meet. There are two
ways to go from names to rows, and neither is always better:

![Walking the rows tests each one in order; following the lists goes from each matching name straight to its rows](images/how/ways.svg)

Before it starts, a search estimates both in one unit, the cost of looking at one row in a walk.
Finding a name's list costs about 12 of those, and each row taken from it 4, or 48 when a size or a
date has to be fetched as well, since that read jumps around where a walk reads in line. The lists
win when the total is less than the rows a walk would pass. A wrong estimate costs time, never a
result.

Both ways then do as little as they can:

- **Stopping early.** Rows found in the order of the list on screen need no sorting: the search
  stops at the last one that shows. The count comes from the counts per name.
- **Skipping blocks.** Sizes and dates are stored in blocks, each with its least and greatest value.
  `size:>1gb` passes over a block whose largest file is smaller, without reading it.
- **Keeping only the best.** Sorted by size, a search for the first 50 keeps 50, and passes over
  every block that holds nothing larger than the smallest of them.

In code: `index-core/src/rows/`, and `rows/plan.rs` for the choice.

## Keeping up with changes

The watcher never tells the index what changed, only which folder to list again, and a listing is
taken as "this folder holds exactly this". Hearing of a change twice, late or merged with another
then does no harm.

New rows go into small sorted runs beside the base, and a deleted row gets a mark. When about
30,000 rows have changed, the segments they touch are written again, two at a time, so a merge never
needs room for a second index.

The hard case is a folder that moves. The index is kept in the order of the folder tree, and a
folder moved to another place takes everything below it along, perhaps a million rows. So the order
is kept apart from the rows, as a short list of stretches:

![The rows stay where they are; the order map goes from one piece to four when the folder Photos moves](images/how/move.svg)

In code: `index-core/src/delta.rs`, `tree.rs` and `merge.rs`.

## Building the first index

Sending five million entries through the writer one by one took 63.5 s; building the index from all
of them at once took 4.5 s. So the first walk does not use the writer.

![Entries are collected in chunks with sorted names, and one merge makes the base; partial snapshots can be searched on the way](images/how/first-index.svg)

Sorting every name at the end would need all of them in memory twice. Instead each million entries
is sealed as a chunk, with its own names sorted and each stored once. The final merge reads the
chunks side by side and always takes the least name left. When the chunks pass 256 MB they move to
a file, so a tree larger than memory can still be indexed.

A search should not have to wait for the end. The first partial snapshot is made at 65,536 entries
and then each time there are four times as many. Because each is four times the one before, all the
partial ones together add about a third to the work of the last.

In code: `index-core/src/first.rs`.

## The Tiny layout

Everything so far keeps the names in memory. The Tiny layout keeps almost nothing there: the index
is one file, read 4 KiB at a time, following the design of
[plocate](https://plocate.sesse.net/). What counts is how many pages a search has to read.

![Four steps of reads: which pages of names can match, those names, their lists, and the rows on screen](images/how/tiny.svg)

It is slower than the other layouts and meant for solid-state disks. On a hard drive each step waits
for the disk to turn, so the app does not offer it there.

In code: `index-core/src/tiny/`.

## Close matches

When a word is not in a name as typed, two looser tests are tried below the exact results. `rprt`
finds `report.txt`, because its letters are there in order. `confgi` finds `config.toml`, because one
swap repairs it: one typo is allowed from five letters, two from nine.

Counting typos against every name would be slow. But a word with one typo, cut in two, still has one
half untouched, and one with two typos, cut in three, still has one third. (Two letters swapped
across a cut spoil both sides, so that form is looked for too.) So the ordinary scan finds the names
that hold any of the pieces, and only those are measured. The measuring keeps a whole
column of the edit-distance table in one machine word (Myers' method, with Hyyrö's rule for swapped
letters). Matches are then ordered much as [fzf](https://github.com/junegunn/fzf) does: letters in a
row and letters at the start of a word count for more.

In code: `index-names/src/fuzzy.rs` and `engine/src/similar.rs`.

## Listing a network share

Listing a folder on a share is mostly waiting for the answer, so many are asked for at once. How many
is right depends on the server: hundreds for a large one, a few for a small box with one disk. It is
found by watching how long the answers take, as some internet protocols do (TCP Vegas, LEDBAT). While
they come about as fast as before, more are sent. When they slow down, either requests are queueing
or the server itself got slower. To tell which, a quarter as many are sent for a moment. If that lists
clearly fewer folders a second, the larger number was worth it and comes back; if not, the rest were
only waiting, and the smaller number is kept. The same is asked at least every ten minutes: in a walk
of hours the app would otherwise take the queue it made for the server's own speed, and send ever more.

In code: `ingest/src/flight.rs`.

## Starting again

The saved index is read back in under half a second at 20 million entries, and answers at once. What
changed while the app was closed comes next. On Windows, NTFS keeps a journal of changes; the app
remembers how far it had read, and lists only the folders named since. Elsewhere it walks the folders
again behind the index that already answers.

In code: `index-core/src/store/` and `ingest/src/journal.rs`.
