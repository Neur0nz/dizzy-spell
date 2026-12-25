# What a search inside files costs

`crates/content/examples/search.rs` runs `content:` searches end to end, as the window does: it
indexes a folder, then lists, reads, decodes and matches the files, with the engine's scan, the
helper processes and the session's store. It prints a line of numbers for each query: the time to
the first match, to 30 matches and to the end; processor time of the app and of its helpers;
allocations and peak heap in the app; resident memory; and bytes read and written.

```
cargo build --release -p dizzy-content --example search
target/release/examples/search DIR zebra zebr '"struct file"' [--index] [--show] [--share]
```

Queries run in order in one session, so the first one starts the helpers and decodes the
documents, and the ones after it find their texts in the store. `--show` prints the files found
with their lines, to compare two builds. `--index` makes an index of the files' words first and
searches with it. `--share` treats the folder as a network share, and waits two seconds after
indexing, so that no answer comes from the attributes a network mount just cached. For numbers
with nothing in the file cache, `echo 3 > /proc/sys/vm/drop_caches` first (Linux, as root).

The numbers below are from December 2026: release build, 4 cores of a virtual machine, files in the
file cache, generated documents. Not measured: Windows, a real share, a person's own documents.

## Without an index

| Files | First search | Another word next | A longer word next |
|---|---|---|---|
| 7,400 documents, 210 MB (Word, PowerPoint, Excel, PDF, text) | 0.58 s, 1.9 s of CPU | 0.12 s | 0.01 s |
| 31,566 files of source code, 475 MB | 0.15 s, 0.50 s of CPU | | 0.05 s |
| 12 logs, 1.5 GB | 0.17 s, 0.58 s of CPU | | |

ripgrep reads the same source code in 0.19 s. The app's heap peaks at 7 MB or less for plain text.
What keeps it quick:

- A text file's bytes go from the read buffer to the match in 32 KB windows, 32 bytes at a time where
  they are ASCII, with no copy in between: about 6 GB/s a thread on logs.
- `pdf.rs` reads a PDF's text operators itself, on hayro's parser, and draws nothing: 1,500 files
  take 0.5 s of CPU, against 3.5 s when each page was drawn to give its glyphs.
- A file known to lack `zebr` is not read for `zebra`.

## With an index of the files' words

"First" is a session's first search, for a word that 30% of the documents hold; "next" is for another
word. The times include the lines of the first 20 rows. The share is the simulated one below.

| Files | Making it | On disk | First | Next |
|---|---|---|---|---|
| 7,400 documents, 210 MB | 1.0 s, 3.1 s of CPU | 3.4 MB | 0.03 s | 0.02 s |
| the same on a share, 2 ms, 1 Gbit/s | 7.3 s | 3.4 MB | 0.05 s | 0.05 s |
| 74,000 documents, 2.1 GB | 14 s, 36 s of CPU | 25 MB | 0.10 s | 0.10 s |
| 11,197 files of source code, 179 MB | 1.5 s, 3.2 s of CPU | 5.2 MB | 0.03 s | 0.03 s |

- Making it holds 40 to 45 MB at its peak, whatever the number of files, and about 90 MB while
  eight threads read big tables of numbers. It writes up to 3.4 times its size, for the merging.
  A search holds 1 to 10 MB, and nothing after it.
- The first row comes when every file is listed, as only then is it known whether the search is
  to ask first: 0.09 s for the 74,000 documents, and 0.2 s for the letter `e`, which most words
  hold. Then come the lines of the rows.
- The group "Inside files" of a search by name (`Engine::known_files`), with 100,000 files in the
  chosen folders: about 35 ms to list them, once for all letters typed of a word. Each letter then
  takes the 5 to 12 ms that the index needs, or some 40 ms for a word every file holds. The names do
  not wait for any of it.

## On a network share

A simulated share: `scripts/simshare.c`, a FUSE file system over a local folder that answers each
request a round trip later and passes bytes at the link's speed. "Link" is the time the link takes
for the files' bytes alone.

| Files | Share | First search | Link |
|---|---|---|---|
| 7,400 documents, 210 MB | 2 ms, 1 Gbit/s | 2.2 s | 1.7 s |
| 2,819 Word files, 109 MB | 20 ms, 100 Mbit/s | 9.1 s | 8.7 s |
| 3,900 documents and text files, 148 MB | 20 ms, 100 Mbit/s | 12.4 s | 11.9 s |
| 30 slide decks of 12 MB, 10 scans of 20 MB | 2 ms, 1 Gbit/s | 0.87 s, 62 of 562 MB read | |
| | 20 ms, 100 Mbit/s | 7.5 s | |

The helpers hold 60 to 76 MB. When the share stops answering in the middle of a search, the search
ends after 15 to 16 s. What keeps it close to the link's speed:

- Up to 32 files are read at once, by one helper; how many is found for each server by how long it
  takes to open a file. A small document is two or three round trips and hardly any decoding.
- An Office file's pictures and the images in a PDF stay on the server.
- Under the cap on a helper's address space, glibc has four arenas: one for each thread would use the
  space up, and every allocation would then be a system call.
