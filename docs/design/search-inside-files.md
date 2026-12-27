# Search inside files

How `content:` and the "Inside files" group work: reading text safely, the scan, the index of words,
and network shares. What a search costs is in [../perf/content.md](../perf/content.md).

## Reading text safely (crates/content)

- `content::extract` reads one file's text: plain text (UTF-8, UTF-16 with or without a
  byte-order mark, else the system's legacy code page), HTML and XML, Word, PowerPoint, Excel,
  OpenDocument, and PDF, whose files hayro parses and `pdf.rs` reads the text of. Every read is
  bounded (`Limits`: 256 MiB file, but for Office files, of which only the parts with text are
  read, and 1 GiB at most (`file::MOST`); 64 MiB per Office part, 16 MiB of text), and a
  decoder panic comes back as `Refusal::Broken`. Text in a legacy code page or UTF-16 is
  converted only as far as the text cap (four times that for HTML), so a 250 MiB Windows-1255
  file costs its bytes and 16 MiB, not three times its size.
- `content::pool::Pool` runs those reads in helper processes: copies of the app's own
  executable started with `--content-worker`, whose `main` calls
  `content::worker::serve_if_asked()` first. A file gets 15 s by default for each piece of it to
  come, and as long for its text to be found; a helper past that is killed, and one that dies is
  replaced. Memory is capped at 1 GiB per helper: a job object on Windows (which also kills the
  helper when the app dies) and `RLIMIT_AS` on Linux. The preview of `dizzy` in the terminal
  reads documents in one such helper too (`crates/cli/src/tui/preview.rs`).
- `content::skip::SkipList` remembers files that timed out or crashed a helper, until their
  size or modification time changes. The helper says which version of a file it opened before
  it reads it; the app itself never asks the file system about such a file, since on a share
  that is gone the answer may never come.
- `content::store::Store` keeps text in 256 KiB blocks, zstd level 1, sealed with AES-256-GCM
  with the block's number as the nonce. Each store has a random key of its own that never
  leaves memory, so its file is of no use once the app has ended.

To measure it on your own files:

```
cargo build --release -p dizzy-content
target/release/dizzy-content bench ~/Documents --store
```

It prints, by kind of file, the files read, megabytes, outcomes, milliseconds per file and the
slowest file; then the wall time, files per second, the helpers' peak private bytes and the
store's size. 7,420 generated documents (212 MB) took 1.7 s with 4 helpers on 4 cores, and 600
mutated PDFs gave no crash and no timeout.

## Fuzzing

`python3 scripts/content_seeds.py` fills `fuzz/corpus/content/` with pdf.js's test PDFs and
small Office files; the deep tier's fuzz step then runs the `content` target on it.

## The `content:` filter (engine)

`content:word` and `content:"a phrase"` parse into `Query::content`; they cannot go in `|` or
`< >`. `content:` alone has all the plain words looked for inside files (`Query::inside`), so
nobody has to know the syntax: the window sets it as a token ("words inside files"), from the
Filter menu, from the button that stands there when no name matches, and from the last line of
the results. Both say how many files it would read (`Engine::files_to_read`), counted by the
core from the extensions the source reads.

`Engine::search_query` gives such a query a handle over the handle of the rest of the query
(`engine::content`):

- The scan lists the rest's matches in the list's order (`keep`, then pages of `rows`) and
  keeps the files the installed `TextSource` reads. Past the guard (`ContentGuard`, 20,000
  files or 2 GB) it lists on but reads nothing until `Handle::consent`.
- Readers (`TextSource::parallel`: two for each helper) read the candidates; a row comes out once
  every candidate before it is decided, so a window never changes once returned. Files on
  network shares have readers of their own number (`share_parallel`), started with the first
  such file.
- Text and words are folded as names are, with each run of whitespace one space: every word
  is a substring, and a phrase matches across lines. `Handle::hit_lines` gives the first line
  holding a word, cut to about 160 characters around it.
- The source gives a text in pieces, and the reader folds and searches each as it comes
  (`engine::content::words`), keeping only what a match across its end needs. Reading stops
  at the piece that settles the file.
- The scan remembers the files that did not hold its words (`content::Memory`, the last four
  scans, 60,000 files each at most). The next scan does not read them again where its words
  hold those: `bud`, then `budget`. They count as read at once, and not against the guard.
- `rows` waits up to 150 ms; `scanning()` says whether more may come. `quick_count` is a bound
  that never falls below the count until the end; `count`, `keep` and `type_counts` wait for
  the end. `cancel` or dropping the handle stops the scan at once, and a stopped scan counts
  nothing. The similar section gives nothing for it.
- Without a source the query is refused ("searching inside files is not available here").

The engine does not depend on this crate. The window installs a source made of
`content::session::Session`, which reads

- local files of plain text in the app itself, 256 KiB at a time and whatever their size, and
  markup up to 4 MiB, as a whole: there is no decoder in between that could hang or crash. They
  are not kept, since the system's file cache holds them already. OneDrive files that are not
  on the disk go to a helper, whose time is limited, and so do links, which may lead to a share
  that does not answer;
- documents, and every file on a network share, through the pool and the skip list. Their
  texts are kept by path, size and time in a session store (key in memory only, deleted at
  the end, at most 256 MB), so a search with other words decodes no document twice.

## An index of words (`content::index`)

`content::index::Index` keeps which words each file holds, on disk, so that a search reads only
the files it shows. The window keeps one, for the folders a person chooses (below).

- A word is a run of letters and digits of the text, folded without accents. Words are kept in
  order in blocks of 128 KiB, each word with the list of its files; a search looks through all of
  them with `memmem`, so `port` finds `report`. One word of letters and digits is in a text
  exactly when it is in one of its words, so the index has the answer. For a phrase, or a word
  with punctuation in it, it says which files hold the parts, and those are read. So are the
  files that may match when accents count.
- It has no text and no order of words. That takes 1.6% of documents' size on disk and 2.9% of
  source code's; lists of every three letters, tried first, left some 8 files to read for each
  one that holds a rare word.
- Characters of scripts written without spaces (Chinese, Japanese, Thai, Lao, Burmese, Khmer) are
  not kept. A file that has any is marked, and read when a search has some too.
- A file is known by a hash of its path, size and modified time, of the version of the reader its
  extension has (`Kind::version`) and of the system's code page: a changed file, or one read by
  an older reader, is not in the index, and is read as if there were none. A file changed within
  the last two seconds is not added, as times are in whole seconds. A change that keeps both
  size and time is not seen, and one on a share is once the index of names has it.
- Kept as "read it each time": plain text over 20 MiB, a file with more than 8 MiB of different
  words, and links. A file that has no text to read is remembered as such.
- New files' words gather in memory, up to 16 MiB and for 30 s, and are then written as a file of
  their own (a segment), after which searches find them; small segments are merged, a block of
  each in memory at a time, so that each is more than twice as big as all the smaller ones. A
  segment is never changed, and is renamed into place when it is whole. `tidy` writes one anew
  once an eighth of its files are out of date. As the program ends, `close` writes what is
  waiting at once and gives up a merge that is under way.
- Everything is sealed, as the store's blocks are, under a random key that is in the index's
  folder (`index::key`): on Windows under the person's own account (DPAPI), elsewhere as it is,
  in a file only they can read. One process at a time has the index open. A segment that is
  damaged, or sealed under another key, is removed, and its files are read again. No two blocks
  have the same nonce: a segment has a random number of 64 bits, and its blocks count up.
- Nothing of it stays in memory between searches: each reads the words' blocks, which the system
  keeps in its file cache while there is room.

The engine asks through `TextSource::recall`, once a search, and then for each file: `Lacks` and
`Unread` files are left out, `Holds` files are found at once, and the rest are read. Only those
count against the guard. The hit line of a file found that way is read once its row shows
(`Handle::read_hit_lines`, eight rows at a time). `crates/content/tests/index.rs` runs the same
searches with and without an index, while files change, and requires the same rows and lines.

### The folders it covers

Settings, Inside files: a switch for each folder, its kinds of files, and folders in it to leave
out (`appcore::inside`, kept in `inside-files.tsv` in the settings folder). It offers Documents,
Desktop, Downloads and the shares that are searched by name; all are off until turned on, and a
share asks once more, with how much there is to read. A share mounted inside a local folder that
is on is not read with it, but only when it is turned on itself. The list is not the one of the
folders searched by name: that one drops a folder that says what the one above it does.

`crates/ui/src/inside/keeper.rs` follows the choice on a thread of its own. A pass lists the
chosen files from the index of names and reads those that are missing, 10,000 between two
looks. It drops what is gone once that is worth writing a segment anew, but at once when the
choice is another than the one it last did so for (kept beside the index), so that a folder
turned off just before the app closes is forgotten at the next start. The next pass waits for the
names to change, and for 50 times as long as the listing took; what files took to read counts too,
but makes that no longer than a minute, as they are not read again. A file that always changes, such
as a log, waits longer each time: 50 times as long as reading it took and at least as long as the
pass rests, then twice that, up to 5 minutes (or 1,000 times its reading, for a big one); one that
changes less often than that is read as it changes. The listing goes by the names' own order and
types (`Engine::files_beneath`), makes way for searches, and does not count as one.

To stay out of the way, it reads at a low priority, in helper processes of its own, half as many as
a search has; stops while a search reads files; and waits while Windows' battery saver is on. Such a
helper gets 8 times as long for a local file, since a busy computer hardly lets it run, and a file
that takes too long is skipped for good. On a hard drive one reader reads, also at the disk's lowest
priority, as several only move the drive's head back and forth. Files that are only online, or that
a server keeps in slow storage, are not fetched: a search does fetch them. What could not be read is
tried again after 5 minutes, then after 10, and so on up to 4 hours; so is a file that makes the
reader panic. Of a share that does not answer a few files are tried every 5 minutes, so that the
other folders are read meanwhile. Where the words cannot be written, as on a full disk, the wait
doubles from 5 minutes to 4 hours too, and 4 MiB are written before anything is read again.

A chosen folder that is not there may be on a drive that is unplugged. On Linux its files then leave
the index of names, as the folder it was mounted at is gone, and their words are kept until it is
back: words do not say which folder they are of, so nothing kept at that moment is dropped before,
but by another choice of folders. (Where the empty folder stays, as one named in `/etc/fstab` does,
its files count as deleted and are read again.)

As the program ends, the words just read are written within the time that stopping has anyway
(`crates/ui/src/ending.rs`). Settings says how many files are read while they are, and "ready" once
searches find them.

### What a search by name shows of it

Plain words are looked for in the index too: files that hold all of them stand under the names, in
a group "Inside files" of three (ten where no name matches), each with its line; "Show all" and
the count at the bottom open it, up to 1,000. Its files come from the index alone
(`KnownFiles::look`): nothing is read but the lines of the rows that show, so typing costs no
reading, and a file the index cannot answer for (a phrase, a script without spaces, one changed
since) is left out. The lines are read once typing rests for 300 ms, and each shows as soon as it
is read. The last line of the results then counts only the other files. A search with
`content:` has no such group, as it is one, and neither have words joined with `|` or grouped.

The files of the chosen folders are listed for the first letter, which shows no group, and serve the
next ones while only the words change (`KnownFiles`, 24 bytes a file, let go with the search). A
letter typed while they are being listed waits for that rather than begin again, and a look for the
words of an earlier letter stops. The names come first, and the group a moment later.

Files that change, and words written since, leave the group as it is until it is looked for again
(`App::follow_known`): 20 times as long after the last look as that took, at least 1 s and at most
15 s. It does not count in how often the names follow the disk, and where it finds the same files
nothing is drawn.

A `content:` search that read for more than 5 s offers to keep the innermost folder with all it
read (`inside::Slow`), or, where that is the home folder or a drive, to choose folders. "Not now"
holds until the app closes. A folder's right-click menu turns it on and off. A folder that was not
in the list yet is kept with every type.

### Scanned pages

Tesseract 5 (`crates/ocr`, sources in `vendor/`) reads PDF pages that are pictures, when Settings
turns it on. It is the one open engine that reads Hebrew, runs on a processor in about a
second a page, and builds into the program: it adds no file to install.

- **Which pages.** Pictures cover at least half the page, and it holds fewer than 100 letters
  (`pdf::walk`). A scanner that wrote its own text layer is left as it is. The index marks a
  document that has such pages as it reads its text, so turning this on needs no second pass over
  the others.
- **Where the words go.** The words of the whole document, pages and text together, are kept under a
  second id (`Id::scanned`), made of the file's and of what read it (engine, languages, model
  files). Other languages are therefore read afresh, and until then the text's words still count.
  A document that only its scanned pages match is listed without being opened (`Told::Scanned`), with
  "On a scanned page" for its line: the text of the pages is not kept.
- **Helpers of their own** (`--scan-worker`), one at a time, in the background class, with eight times
  the usual time. They draw a page at 300 dpi in shades of grey, at most 300 pages a file. A file
  that ends one is not read again until it changes (`scan-skips`).
- **When.** After every other file, newest first, a minute at a time between looks for changed files.
  None is begun on battery saver or while a search inside files runs; one that was begun is read
  to its end. After five failures in a row the rest wait.
- **Models** (`inside::models`) are downloaded with the system's `curl` to `ocr-models`, beside the index
  of words, and checked against the SHA-256 in `appcore::inside::LANGUAGES`. A file put there by hand under
  the same name, such as `eng.traineddata`, is used as it is. They are Tesseract's "fast" ones: the
  "best" get 1 to 2% more of the words, in more than twice the time. Hebrew's is `heb_rivok`, which read 97.6% of
  the words of made-up pages where Tesseract's own read 90.2%, and reads English beside it. Its
  versions 2.0 and 2.1 may not be used commercially; 2.2 is CC BY-SA 4.0, which asks for the credit in Settings.
- **Left out.** Chinese, Japanese and Thai, whose words the index does not keep (no spaces between
  them); photos and pictures; pages lying on their side; Android.

What a whole search costs, and how to measure it: [`docs/perf/content.md`](../perf/content.md).

## The words in the preview

A file found by its text is previewed from the first match, with every match marked
(`crates/ui/src/found.rs`). What was found is part of what the preview is asked for, so its loader
goes to the match before anything shows, and the first frame has it in view.

- What counts as a match is told by the search's own matcher (`engine::TextWords`), so accents and
  a phrase that goes on over a line's end are found as the search found them. It looks at the text
  as the pane shows it: in Markdown that is without the marks around bold words and links, so a
  phrase the file writes as `**annual** budget` is marked and one that is only in a link's address
  is not. A phrase that goes from one paragraph, cell or line of a Markdown code block to the next
  is found by the search but not marked.
- A long text file is read to the match, which its index of lines makes the start of the window
  shown. A document, a table and Markdown are read further from the start until the match comes, or
  the most the pane shows of one. A PDF's pages and a workbook's sheets are looked through for up to
  1.5 s; after that the preview starts at its top.
- A PDF is shown as pictures, so where its words are is asked of the page: it is run through the
  renderer's interpreter once more, with a device that takes down the characters and their boxes
  (`crates/preview/src/pdf/text.rs`). The text of a scanned page is found if the scan has a layer
  of it. The pane holds the pages around the view, 24 at most, and leaves room for all.

The pane's find line (`crates/ui/src/app/finding.rs`) marks with the same code the words typed in
it, and goes from match to match. Where the matches are is looked up apart from the preview and off
the interface thread (`crates/ui/src/preview/places.rs`):

- A text file (each line as far as it is shown) and a PDF are read whole, wherever the pane is in
  them. A document, a table and
  Markdown are read as far as the pane shows any, and the pane then shows them that far, as a match
  it could not go to would only confuse.
- A match is told by its row (line, block, cell or page) and which one of that row it is. The views
  count the same way as they mark, so the two agree on which is the current one.
- 10,000 matches at most are told apart ("1 of 10,000+"). A newer look, for the next letter or
  another file, ends the one before.
- The text of a PDF's pages, about 2 ms a page to read, is kept while the file is selected, up to
  32 MiB, so that the next letter finds it read.

## Files on network shares

A share is not a local disk: every byte crosses the network, the server serves others too,
and reading documents in bulk off a file server is what company security software (DLP,
ransomware detection) watches for. So for candidates on a share (`TextSource::on_share`: a
UNC path on Windows, a path under a network mount on Linux):

- The guard asks sooner: past 5,000 files or 500 MB on shares (`Guard::share_files`,
  `share_bytes`), about a minute over Wi-Fi or a VPN where 2 GB would be several. The
  question says how many are on shares and their size.
- One helper reads up to 32 of them at once, on a thread each (`pool::SHARE_AT_ONCE`). A small
  document costs a few round trips and hardly any decoding, so the time goes into waiting, and
  two at once left the network idle: 28 s for 7,400 documents that it carries in 1.7 s.
- How many it is given at once is found for each server by how long it takes to open a file, with
  the limiter the walk uses for its listings (`ingest::Flight`): more while opening stays as
  quick as it was, fewer once it slows, at least 4. Together they are 64 MiB at most, and a
  bigger file is read alone, in a helper of its own. They get their turn in the order asked for:
  a big file near the top would hold all rows back if smaller ones went past it.
- Only what holds text is fetched. A zip's directory leads to an Office file's text parts, and a
  PDF is read 256 KiB at a time, over the image streams in it: 562 MB of slide decks and scans
  took 62 MB of reading.
- The helper says when a file is open and when each piece of it came, and the 15 s begin anew
  with each, so a big PDF over a slow link is not cut off for the link's sake.
- Once four files in a row waited 15 s and did not open, or five failed at once for want of an
  answer (off a VPN, say), the server is taken to be gone
  (`crates/ingest/src/outage.rs`): those waiting for it time out at once, and it is tried again after
  1 s, 2 s, 4 s and so on up to 15 s. A search on a share that goes away ends 15 s later, or 30 s
  if fewer than four of the files it was reading were still to be opened.
- When the helper dies, which file did it is not known: each it was reading is read again in a
  helper of its own, and the one that ends that too is the one to blame. When one file takes too
  long, the helper gets no new files, and ends with the others it has. Nor does it while each of
  its threads has a file: were all stuck on one server, those of another would wait behind them
  until their own time was up.
- A read that fails in the middle of a file is told as such, and the file read again by the next
  search. The readers of zips and XML take it for the end of a part or for damage, so what reads
  the file for them (`file::Window`) keeps the error.
- A timeout there is kept for the session only (`Session::read`), not in the skip
  list: the next session's network may be faster. One of a file that did not even open is not
  kept at all, and the others only until their server is found to be gone. A crash still goes in
  the skip list, since decoders crash on what a file holds.

The session store forgets everything when the app closes, so every run reads the same documents
over the network again; keeping their text between runs is not planned.
Busy answers from the server while reading are not backed off yet, as the walk's listings are.
