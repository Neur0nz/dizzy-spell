# Dizzy Spell

**Find any file by name the moment you type it.** Dizzy Spell is a file-name search for
Windows 10+ and Linux, in the spirit of voidtools Everything. It needs no admin rights and no
background service: download one file, run it, and start typing. Or, on Windows, run the
installer, which puts `dizzy` on your PATH, starts with Windows and keeps itself up to date.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/search-dark.png">
  <img alt="The search window: the word report typed, and ten matching files with their folder, size and date" src="docs/images/search-light.png" width="1040">
</picture>

- **Instant.** Results update on every key. A search across 10 million names takes from a
  microsecond to about 2 ms on a desktop CPU (Intel i7-9700K), well inside one screen frame.
- **Always current.** The index follows changes on disk as they happen and is saved, so the
  next start is searchable straight away. A 20-million-entry index opens in about 0.3 s.
- **Small.** You choose how much memory it may use. A 20-million-entry Windows index fits in
  about 415 MB, and typing still paints in about 2.3 ms.

## Download

Get the latest release from the [releases page](../../releases/latest):

| File | What |
|---|---|
| `DizzySpell-win-Setup.exe` | Installs both for Windows, for you alone (no admin), and keeps them up to date |
| `dizzy-spell-windows.exe` | The search window, for Windows |
| `dizzy-windows.exe` | The `dizzy` command-line search, for Windows |
| `dizzy-spell-linux` | The search window, for Linux (x86-64) |
| `dizzy-linux` | The `dizzy` command-line search, for Linux (x86-64) |
| `dizzy-spell-linux-x86_64.tar.gz` | Both for Linux, with `install.sh` |
| `THIRD-PARTY-LICENSES-*.txt` | The licences of the libraries, fonts and icons inside, per system |

Each program is a single executable: put it anywhere and run it.

- **Windows:** the programs are not signed yet, so SmartScreen may warn about an unknown publisher
  the first time.
- **Linux:** `chmod +x` it first. Or unpack the tarball and run `./install.sh` (add `--dz` for the
  [folder jump](docs/guide/command-line.md#jumping-to-folders)): it puts both programs in `~/.local/bin` and Dizzy
  Spell in the applications menu, with no root, and `./install.sh --uninstall` takes them out again.
- **Android:** there is an app too, which you build yourself for now: see
  [its readme](crates/android/README.md).

## What it does

- **Learns what you open.** The files you use most, for the words you typed, come above the rest.
- **Forgives accents, case and the wrong keyboard.** `resume` finds `résumé`. With
  [two layouts](docs/guide/keyboard-layouts.md) on, `ןמהםןבק`, typed while the keyboard was still
  on Hebrew, finds `invoice`.
- **Catches up without rereading the disk.** On Windows a restart reads the NTFS change journal and
  lists only the folders that changed while it was closed.
- **Handles network shares.** Many folders are listed at once, so a slow link costs far less, and a
  share that is offline keeps its entries.
- **Searches inside files.** `content:budget` reads PDF, Word, Excel, PowerPoint, OpenDocument and
  plain text. Folders you choose are read ahead, so their files show as you type.
- **Shows what fills the disk**, as a map you can search and clean up from.
- **Does the small things.** `20% of 350` shows the answer, `>ping example.com` opens a terminal,
  `ps:` lists what is running and `kill:` closes it.
- **Works in the terminal.** `dizzy` searches as you type, with previews, and `dz proj` jumps to the
  folder you use most.
- **Stays out of the way.** It lives in the tray, and Alt+Space summons it from anywhere.

## Searching

| Write | Finds |
|---|---|
| `report 2024` | names containing both words, in any order |
| `"q 3"`, `!draft` | a phrase; names without a word |
| `ext:pdf`, `*.tar.gz`, `rep*.txt` | an extension, a pattern |
| `size:>10mb`, `dm:7d` | larger than 10 MB; changed in the last seven days |
| `in:projects`, `docs/report` | beneath a folder |
| `*.pdf\|*.docx`, `regex:^\d{4}-` | either of two; a regular expression |

The [guide](docs/README.md) has the [whole syntax](docs/guide/search-syntax.md), the window and the
command line. `dizzy --help` lists the command line's options.

## How fast

| | |
|---|---|
| Search 10 million names (i7-9700K) | 0.001 to 2.3 ms |
| Open a saved 20-million-entry index | about 0.3 s |
| First search after opening | 5 to 7 ms |
| `size:>1gb` over 20 million entries | under 1 ms |
| First index of a 3.1-million-file home folder (Windows, SATA SSD) | about 4 s |
| Memory for a 20-million-entry Windows-like index | about 415 MB |
| Peak memory while building it | about 1.1 GB |

[The results](docs/perf/results.md) shows what more kinds of search cost and how to measure your own
computer, and [the algorithms](docs/algorithms.md) explains, with pictures, why it is fast.

## Privacy

Your files' names, what is in them and what you open stay on your computer. Only the copy that the
Windows installer sets up goes online by itself: once a day it asks GitHub for a new version.
[Where things are kept](docs/guide/files.md) lists the app's files.

## Contributing

Dizzy Spell is written in Rust with an [Iced](https://iced.rs) window. To build it, run the
checks, or find your way around the code, see [CONTRIBUTING.md](CONTRIBUTING.md). Report
security problems privately, as [SECURITY.md](SECURITY.md) explains.

## Licence

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your
option. The bundled IBM Plex fonts are under the [SIL Open Font License](crates/ui/fonts/LICENSE-OFL.txt),
and the patched copies of iced and winit in `vendor/` keep their own licences.
