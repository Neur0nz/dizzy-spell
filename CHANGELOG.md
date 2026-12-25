# Changelog

What changed in each release of Dizzy Spell, newest first. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/). Each release's notes on GitHub are its section
here (see the `release` skill in `.claude/skills/`).

Versions up to 0.4.0 came out before this repository was public, so they have no tag here.

## [Unreleased]

### Added
- **Tiny layout.** Settings > Memory > Tiny keeps almost nothing in RAM: the index is searched
  from its own file through an 8 MB cache, in the style of `plocate`. The first screen of
  results at 20M entries comes back in about 5 ms. Changes on disk are picked up at the next
  start rather than live, and the count shows "at most N" until the exact number arrives. It
  is not offered on a hard drive, where it acts as Auto.
- **Hard drive mode.** When the index is saved on a spinning hard drive, it is read front to
  back in long reads and kept in memory, so no search waits on the disk. Opening a modeled
  20M-entry index drops from about 15.7 s to 3.4 s. If the memory limit is too small for this,
  Settings > Memory says what it costs and offers an "Allow N MB" button.

## [0.4.0] - 2026-12-05

**Heads up:** the saved index has a new format. The first start after upgrading builds the
index again from a walk of your drives.

### Added
- **Memory limit.** Settings > Memory sets how much RAM the index may use (Auto, 512 MB, 1, 2,
  4 or 8 GB) and a layout: Full, Packed, Rows on disk, or Auto. It also shows what the index
  holds in memory and on disk. Under a limit, the index keeps its row lists on disk and reads
  them ahead in parallel, and keeps names compressed when they would not fit raw. A 20M-entry
  Windows-like index drops from about 960 MB to 415 MB, and typing still paints in about
  2.3 ms at p95. The Tiny layout is not built yet and acts as Auto.
- **Usage ranking.** The window learns what you open. Up to 5 top hits show above the results,
  suggestions fill the first view, and the actions menu can pin, lower or forget an entry.
  The command line gains `dizzy z` (zoxide-style jumps), `dizzy usage`, `dizzy add`,
  `dizzy init bash|zsh|fish|powershell` and `dizzy import zoxide|recent`.

### Changed
- **The index opens in about 0.3 s** instead of 2 s at 20M entries (new index format with
  checksums and a background audit).
- **Faster first search** after opening: about 50 ms down to 5 to 7 ms.
- **Size and date filters are fast.** `size:>1gb` at 20M entries went from 1.2 s to under
  1 ms, and type-tab counts no longer scan the whole index.
- **Faster name typing** on loose trees: 4 to 6 letter queries up to 2 times faster.
- **Lower memory while indexing.** The first index spills to disk past 256 MB, so the 20M
  crawl peak drops from about 3.1 GB to 1.1 GB, and there is no 4 GiB limit any more. Index
  rewrites and merges hold far less too.
- **Network shares use far less memory:** 4 bytes per folder for rescan times, down from about
  200.
- **Quicker summon after Windows trims memory:** the first results come back faster.
- **`folder:` queries** skip names no folder has, so a cold `folder: src` went from 48 ms to
  3 ms.

### Fixed
- Windows: no console window opens beside the app any more; closing it used to close the app.
- Windows: dragging and resizing the window no longer lags.
- The results no longer flicker while typing a query with no matches.
- A damaged page in the saved index is now noticed during a search, and the index is rebuilt.

## [0.3.0] - 2026-12-04

### Added
- **Search in two keyboard layouts.** An optional setting under Settings > Search, off by
  default. When it is on, a query also runs as if it had been typed on your other layout, so
  typing `ןמהםןבק` with the keyboard on Hebrew finds `invoice`. If both readings find
  something, up to 3 rows of the other reading appear above the list, and Tab swaps the two.
  The layouts are read from the system on Windows and on Linux (X11/XKB).
- **Filters on any layout.** A filter typed on a non-Latin layout becomes that filter at its
  colon, so `קסא:פגכ` becomes `ext:pdf`. A leading `:` writes a filter in Latin from the
  first key, and filter names are suggested as you type, with Tab to complete them. This
  works even with the two-layout setting off.

### Changed
- **Shortcuts work on any keyboard layout.** Ctrl+K, Ctrl+S, Ctrl+I, Ctrl+, and Ctrl+C now
  work while a non-Latin layout such as Hebrew is active. They follow your own Latin layout,
  so Dvorak users get the key they expect.
- **Smoother hover on Windows.** The window no longer waits on vsync on Windows, which cuts
  the lag when the pointer moves over results.
- **Faster broad searches.** Queries that read every matching name now scan on several cores.
  Counts and type-tab totals at 10M entries are about 1.3 to 2.5 times faster.

### Fixed
- A match count could be off by one when a saved index listed a name with no files left.

## [0.2.0] - 2026-12-04

### Added
- **Ignore case in every script, and accents by default.** `ÉCOLE` finds `école`, `ПРИВЕТ`
  finds `Привет`, and `resume` finds `résumé`. Settings > Search > Match accents turns accent
  matching on, and `accents:` or `noaccents:` sets it for one query. Highlights follow the
  same rules.
- **More columns to index, off by default:** created time, accessed time, owner, and the
  hidden, read-only and system flags. Turn them on under Settings > Also index, then search
  them with `dc:`, `da:`, `owner:` and `attrib:`. The preview pane shows them, and a search
  that needs one you have not turned on says so, with a button to open Settings.
- **Share rescan interval** under Settings: Never, every 6 hours, daily (the default) or
  weekly.
- **Windows: quick catch-up after a restart.** With a saved index, the app reads what changed
  from the NTFS change journal instead of walking every drive again. No admin rights needed.

### Changed
- **Alt+Space shows the summon window in about 7 ms** instead of about 39 ms.
- **Long result lists scroll smoothly.** Only the rows on screen are built, and long names and
  paths are shortened to fit the row instead of wrapping.
- **Network shares index faster.** Many folders are listed at once (a share with 20 ms round
  trips walks several times faster), rescans skip folders that have not changed, and a burst
  of changed folders shows up together rather than one by one.
- **Polite background indexing.** Catch-up and rescans run at low priority, and walks of hard
  drives wait until the PC is idle, so the indexer stays out of your way.
- **Faster catch-up after a restart**, about 1.5 times faster at 1M entries.
- **Type-tab counts in one pass:** 2.5 to 4.7 times faster at 10M entries.

### Fixed
- The window crashed on a file name, folder or previewed line that mixed left-to-right and
  right-to-left text around a paragraph separator.
- `in:` with a Windows path such as `in:c:\users` found nothing.
- One network share that was offline at start stopped indexing and watching for every folder.
  Now the other folders are indexed, and the share is picked up when it comes back.

## [0.1.0] - 2026-12-04

The first release: fast file-name search for Linux and Windows 10+, in the spirit of
voidtools Everything, with no admin rights, no installer and no service.

### Added
- **The window (`dizzy-spell`).** Results appear as you type, with type tabs (files, folders,
  code, documents, images) and a preview pane. It lives in the tray, and a global shortcut
  (Alt+Space by default, changeable in Settings) summons a compact search window. Only one
  copy runs at a time.
- **The command line (`dizzy`).** It answers from the window's saved index without taking it
  over, or walks the folders itself with `--walk`.
- **A live, saved index.** The first start reads your home folder (Linux) or fixed drives
  (Windows) and is searchable while it reads. Changes on disk are followed, and the index is
  saved, so the next start is searchable at once.
- **The query language:** words, `"quoted phrases"`, `!exclusions`, `ext:` and `*.rs`,
  `file:`, `folder:`, `type:`, `size:`, `dm:` for modified dates, and `in:` for a folder.
- **Indexing settings:** folders to skip by name or path, and how unreadable folders are
  reported, saved and applied without a restart.

