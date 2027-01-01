# Changelog

What changed in each release of Dizzy Spell, newest first. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/). Each release's notes on GitHub are its section
here (see the `release` skill in `.claude/skills/`).

Versions up to 0.4.0 came out before this repository was public, so they have no tag here. Most of
0.5.1 was made before that too, so its entries name no pull requests. 0.5.0 has a tag but nothing to
download: its release was locked before the files were attached. 0.5.1 is the same program.

## [Unreleased]

## [0.12.0] - 2027-01-01

Dizzy Spell runs from a network drive or a USB stick and keeps everything there, computers that index
the same network share can read it once between them, and Settings has a button of its own.

### Added
- **A portable copy.** Make a folder named `dizzy-spell-data` beside the program, and its settings,
  index and history stay in it, on a USB stick or a network drive. Your settings go with you; each
  computer's index, indexed folders and history are kept apart, so two computers can run the same copy
  at once. On Windows the program goes on running if the drive goes away (#77).
- **The index on a network drive.** Settings > Memory > Index folder now takes a network folder. The
  index is then held in memory, so searches go on while the drive is away, and it is saved again once
  the drive is back (#77).
- **Share listings with your other computers.** When several computers index the same network share,
  one reads it and the others take its list, so a new computer can search it almost at once: in a
  simulated test with 66,000 files and folders, 0.2 seconds instead of 7. Turn it on at each computer
  in Settings > Folders > Network shares. It is off by default, because anyone who can open the share
  can then read the names, sizes and dates of everything you can see there. It has not been tried
  on a real NAS yet (#78).
- **A Settings button** beside Actions in the bottom bar (#76).

### Changed
- Settings has a "Back to search" button at the top left, in place of the faint link at the right. Esc
  still works (#76).

## [0.11.1] - 2026-12-30

Dizzy Spell starts on a Windows PC that does not have Microsoft's Visual C++ runtime.

### Fixed
- On a freshly set up Windows, the app and the `dizzy` command could fail to start because
  VCRUNTIME140.dll or MSVCP140.dll was missing. What they need is now built in, so nothing else has to
  be installed (#72).

## [0.11.0] - 2026-12-30

A folder's preview opens files and has the right-click menu, the results use the whole width of the
window, and long paths keep the folders that tell you where you are.

### Added
- **Open files from a folder's preview.** A double click opens a file or folder listed there, and a
  right click has the menu that a result has. On a touch screen a tap opens it and a long press has the
  menu. What an archive's preview lists stays as it was, since it is not on the disk (#66).

### Changed
- **The results fill the window.** On a wide window the names and folders get the room that used to
  stay blank beside them, and columns can be dragged wider into it (#65).
- **Long paths are cut in the middle.** They keep the folders from the top that fit, and the last one:
  `C:\Users\ada\…\Published` instead of `…\Board meetings\Published`. The disk space window, Settings
  and the terminal do the same (#64).
- **The bottom bar shows what the app uses:** its memory, its index on disk and its share of the
  processor, where the window is wide enough. If you had turned this off it stays off, and "Show use in
  the bottom bar" in Settings hides it (#67).
- **New installs keep the date each file was created,** so `dc:7d` and sorting by it work at once. It
  adds about 8 MB per million files. An index you already have stays as it is: turn the created date
  on in Settings > Extra details (#67).

### Fixed
- Cells that start in Hebrew or Arabic were blank in the preview of a spreadsheet (#63).

### Security
- On Linux, another program on the same desktop could make Dizzy Spell use up memory or stop, with a
  message made for it (RUSTSEC-2026-0741, in the zvariant library) (#69).

## [0.10.0] - 2026-12-29

Reopening Dizzy Spell no longer reads whole network shares again, names that are cut off show whole
under the mouse, and Settings says which version you have.

### Added
- **Settings > About** says which version you have and has a button for updates. In an installed copy
  on Windows, "Check for updates" downloads a newer version and then offers "Restart now". The portable
  Windows copy and Linux ask GitHub when you press it, and link to the download. On Android the button
  opens the newest release in the browser (#57).
- **Cut-off text shows whole in a tooltip.** Rest the mouse on a name, folder or other value that ends
  in "…". It works in the results, the start page, previewed folders and archives, menus and the
  bottom bar (#58).

### Changed
- **Network shares after a restart.** Only folders that changed are read again, also on the first start
  after an index was built. Your own drives come first, and shares are checked afterwards, one at a
  time. On Windows, shares are not checked at all if Dizzy Spell was closed for less than 5 minutes: a
  file that another computer changed in that time shows at the next scheduled reading (#59).
- The status panel says what was read at the start, and why where that was everything (#59).
- Following changes takes less processor time while many folders change: in a test on Linux with 4,000
  of them, about half as much for each change (#60).

### Fixed
- One folder that cannot be read, or one share that is offline, no longer makes every share be read
  again at each start. It is tried again by itself (#59).
- Closing the app during a check of the shares no longer starts that check over the next time (#59).
- **Memory that grew for as long as the app ran.** Folders made and deleted left a little behind for
  good, and changes piled up without a limit while the app was busy. In a test on Linux, 250,000 writes
  to one file during a long reading took 3 MB instead of 137 (#60).
- On Linux, when the system drops changes on local drives because too many came at once, the network
  shares are no longer read again for it (#60).
- Looking for updates on a dead connection now ends after a minute. Before, it could wait without end
  and stop the daily look (#57).

## [0.9.0] - 2026-12-28

The preview can be searched and copied from, and the start page shows what you opened last.

### Added
- **Find words in the file you preview.** F3, or the magnifier beside the file's name, opens a line
  that counts the matches and marks them all. Enter or F3 goes to the next and Shift+F3 to the one
  before. It works in text, code, Markdown, Word files, slides, spreadsheets and PDFs, but not in
  scanned pages. The line stays open as you go from file to file (#52).
- **Copy text out of a preview.** Drag over it with the mouse and press Ctrl+C. A double click takes a
  word, a third click the line or paragraph. It works in the same kinds of file, and the cells of a
  spreadsheet paste into Excel or Google Sheets as a table. With nothing selected Ctrl+C copies the
  file's path, as before. On a touch screen a finger still only scrolls (#53, #54).
- **Recently opened.** With an empty search box, the window, the small window that Alt+Space summons
  and the terminal list the last five other things you opened in Dizzy Spell, newest first, below the
  suggestions (#51).
- **"Search inside its files"** in a folder's preview starts a `content:` search of that folder (#52).

### Changed
- "Suggested" lists five things instead of twelve, to make room for "Recently opened". If you pinned
  more than five, all of them show, up to twelve (#51).

## [0.8.0] - 2026-12-27

Pages of the system's settings can be found by name, results show sooner after each key, and a long
listing of a network share no longer swamps its server.

### Added
- **The system's settings are found by name,** on Windows and on Linux with GNOME or KDE. Type
  `bluetooth`, `display` or `wifi` and Enter opens that page. Other words for it work too, such as
  `wallpaper` or `uninstall`, and so do the Hebrew names, except on KDE. `settings:` lists every
  page, and `settings:sound` those about sound. "Find system settings" in Settings > Search keeps the
  pages out of ordinary searches (#39).

### Changed
- **Results show sooner after a key.** The letter and its results are drawn together when the search
  is quick. In a test on Linux with 150,000 files, results showed 3 to 10 ms after the key, down from
  19 (#40).
- **A folder's or an archive's preview looks like the results:** each line has its icon, a larger
  name, its size, and its date where there is room (#41).
- **The search glass winds up its curl** when the pointer comes to it, in place of the tilt. With
  reduced motion it only brightens and grows (#43).

### Fixed
- **Long listings of a network share** no longer ask the server for more and more folders at once.
  In a test with an old version of Samba it had 5 to 12 requests waiting instead of 256, and answered
  each in 7 to 18 ms instead of about 600, with as many folders listed a second (#38).
- An app whose name matches shows also when no file does. Before, the window said only "No names
  match", though Enter opened the app (#39).
- A menu that stands open, and new files that the search does not find, no longer make the window
  draw itself again (#40).

### Security
- On Linux, another program on the same desktop could cut Dizzy Spell off from the tray icon and the
  screen reader with one message (RUSTSEC-2026-0724, in the zbus library) (#42).

## [0.7.0] - 2026-12-27

The Windows key alone can open the search, text on Windows is drawn by Windows itself, and the
window keeps still while you type. An old NAS that serves badly is left to Windows' own listing.

### Added
- **The Windows key opens the search,** if you turn on "Open search with the Windows key" in
  Settings. A tap of the key opens Dizzy Spell in place of the Start menu; Win+E, Win+L and the
  other combinations work as before, and Ctrl+Esc or the Start button still opens the Start menu.
  While a program that runs as administrator is in front, the key opens the Start menu (#31).
- **Settings open from the small window** that Alt+Space summons, with Ctrl+, or from its Ctrl+K
  menu (#32).

### Changed
- **Text on Windows is drawn by Windows' own DirectWrite,** so letters look as they do in other
  programs. Chinese at 150% and 200% scaling gains the most: its strokes no longer run together
  (#34).
- **Less work while you scroll.** The mouse wheel draws about half as many frames as before, and a
  change on disk that your search does not find draws none (#33).

### Fixed
- **Slow listing on an old NAS,** on Windows. "Fast share listing" now leaves a server that goes
  silent, keeps dropping the connection or fails every folder to Windows' own listing for a while,
  by itself, and tries it again later. One that allows few requests at once is listed faster: in a
  test with an old version of Samba, 8,000 folders took 7 seconds, down from 51 (#35).
- Parts of the window no longer move while you type: the order button in the bottom bar, the field
  of the Actions menu, the preview under its folder names, and the results, which the top hits could
  push down a moment after they showed (#33).

## [0.6.0] - 2026-12-25

Scanned PDFs can be found by the words on their pages, deleting is quick and has its keys, a file's
menu holds only what is for that file, and text on the desktop is larger and sharper.

**Heads up:** Ctrl+K no longer lists what can be done with the selected file. That is a right-click,
Shift+F10 or the Menu key; Ctrl+K has what the window itself can do. If you keep folders ready for
search inside files, their PDFs are read once more after the upgrade, to note which are scans.

### Added
- **Scanned PDFs are searched too,** on Windows and Linux. Turn on "Read scanned pages" in Settings >
  Inside files, and `content:` finds a scan by the words on its pages, in the folders you keep. It
  happens on your computer, in the background, at about a second a page. There are 35 languages,
  Hebrew among them; each is downloaded once, 0.4 to 8 MB (#27).
- **The preview shows why a file was found.** After a search inside files it opens at the first match,
  with every match marked, in text, code, Markdown, documents, spreadsheets and PDFs (#26).
- **Delete and Shift+Delete** work in the results, on a file or folder you clicked or moved to.
  Delete moves it to the Recycle Bin (Trash on Linux); Shift+Delete asks, then deletes it for good,
  folders too (#21).
- **Shift+F10 and the Menu key** open the selected file's menu (#21).

### Changed
- **Two menus with nothing in common.** A right-click, or a long press on a phone, shows what can be
  done with that file. Ctrl+K and the Actions button show the filters, the order, the columns,
  disk space, what is running and the settings (#21).
- **Deleting is quicker.** The row fades at once and leaves the results as soon as the file is off
  the disk. On a Windows 11 PC a file is in the Recycle Bin in 11 to 14 ms, down from 27 to 60, and a
  folder of 3,000 files in under 50 ms (#21).
- **"More options" on Windows,** Explorer's own menu, opens in under a tenth of a second when its
  file's menu has been open for a moment. It took 0.6 to 1 second (#21).
- **Larger, sharper text on the desktop.** File names are 16 px, up from 13, and as many rows fit as
  before. Small letters are drawn as Windows draws them, with its own contrast, or the one you chose
  in its ClearType tuner (#23). The names on the disk space map are larger too, 14 px (#28).
- **`dz` asks Dizzy Spell while it runs,** in the tray too, so it finds a folder made a moment ago
  (#20).
- **A click on a suggestion selects it** and shows its preview; a double-click or Enter opens it, as
  with a result. On a touch screen one tap still opens it (#18).
- **The index status lists every folder that could not be read,** with the reason, up to 1,000, and
  scrolls. It named six (#19).

### Fixed
- The preview pane no longer flashes empty on the way from one file to the next (#25).
- The content no longer jumps up and down while the window is resized (#29).
- Every page of a long PDF can be scrolled to in the preview, not only the first 24 (#26).
- The index status showed zeros, gaps and wrong numbers in many states. A time left and a progress
  bar now show only where they can be told, the places add up to the total, and "live" is said only
  of a place whose changes are being followed (#19, #22).
- With the Tiny layout, a change to the settings made while the index was being saved could be lost,
  so that a folder taken out of the index stayed in it (#22).
- Where the Recycle Bin cannot take a file (a USB stick, a network share, a file too large), the
  window says why and asks before it deletes anything. A question from Windows could open behind the
  window (#21).
- On Windows, text in the small window that Alt+Space summons was blurry (#28).

## [0.5.1] - 2026-12-25

The first release anyone can download, and the first with an Android app.

**Heads up:** `dizzy init` now makes a jump command named `dz`; it used to be `z`. Add
`--cmd z` to keep the old name.

### Added
- **An Android app.** The same search on phones and tablets with Android 8 or later: by touch, with
  Share and Open with, TalkBack, a Quick Settings tile, and Dizzy Spell in the system's file picker.
- **Installers.** On Windows a Setup.exe that needs no administrator, starts with Windows and
  updates itself; on Fedora an .rpm; on other Linux systems a tarball with an `install.sh`.
- **Search inside files.** `content:budget` lists the files whose text holds the word: plain text,
  PDF, Word, Excel, PowerPoint and OpenDocument. Settings > Inside files keeps chosen folders ready,
  so that such files show as you type.
- **Disk space** (Ctrl+Shift+D): a map of what fills the drive, the largest files, suggestions of
  what can go, and a list to look over before anything moves to the Recycle Bin.
- **What is running.** `ps:` lists programs with their memory and processor use, `kill:` closes one,
  and a file's menu says which programs have it open.
- **A preview pane** (Ctrl+I) for text, code, Markdown, pictures, PDF, documents, spreadsheets and
  archives.
- **Sums, units and dates in the search box**, such as `72 kg to lb` or `today + 3 weeks`, and `>`
  to run a command in a terminal.
- **`dizzy` searches as you type in the terminal**, with a preview and a menu of actions.
  `dizzy init --install` sets `dz` up in your shells.
- **More to search with.** Wildcards, `regex:`, `case:`, `ww:`, `startwith:`, `endwith:`, `path:`,
  either-or with `|` and groups with `< >`, folder words such as `docs/report`, and `in:docs`
  for a folder of that name anywhere. Names that nearly match, such as a typo, show under the exact
  ones.
- **Results as a table.** Choose, move and resize the columns, sort by any of them, and make rows
  tall enough for photos. Copies of a file can show as one result.
- **Folders to index** is one list of folders to index or leave out, with network shares only where
  you choose them. A change to it reads what is new and nothing else.
- **Apps in the results,** suggestions while typing, and the system's own file icons.
- **Colours, accents, pure black and more contrast** in Settings, and support for screen readers on
  Windows and Linux.
- **A Tiny layout** (Settings > Memory) that keeps a few tens of MB in memory and searches the index
  from its file, for solid-state drives.
- **On Windows, administrator access if you turn it on,** to read a whole drive's list of files at
  once.

### Changed
- **Results show sooner.** At a million entries the first rows come about 6 ms after a key.
- **Less memory.** On Linux at 20M entries, about 350 MB after searching, down from about 580, and
  a quarter as much for following changes.
- **Network shares are read many folders at a time,** ease off when the server is busy, and go on
  where they were after the connection drops.
- **An index saved on a hard drive** is read front to back and kept in memory, so no search waits
  for the disk.
- **Starting and closing are quicker,** and the index is also saved when you sign out or shut down.
- **The window** was redrawn throughout: smoother scrolling, sharper text, menus at the pointer, and
  no work while it is hidden.

### Fixed
- A few folders that cannot be read no longer stop the indexing: they are tried again, and listed in
  the status panel.
- Hebrew and other right-to-left names show and edit in the right order.
- No white flash when the app opens with a dark theme.
- When the graphics driver fails or hangs, the window draws without it, and a crash leaves a log you
  can send.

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

[Unreleased]: https://github.com/Neur0nz/dizzy-spell/compare/v0.12.0...HEAD
[0.12.0]: https://github.com/Neur0nz/dizzy-spell/compare/v0.11.1...v0.12.0
[0.11.1]: https://github.com/Neur0nz/dizzy-spell/compare/v0.11.0...v0.11.1
[0.11.0]: https://github.com/Neur0nz/dizzy-spell/compare/v0.10.0...v0.11.0
[0.10.0]: https://github.com/Neur0nz/dizzy-spell/compare/v0.9.0...v0.10.0
[0.9.0]: https://github.com/Neur0nz/dizzy-spell/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/Neur0nz/dizzy-spell/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/Neur0nz/dizzy-spell/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/Neur0nz/dizzy-spell/compare/v0.5.1...v0.6.0
[0.5.1]: https://github.com/Neur0nz/dizzy-spell/releases/tag/v0.5.1
