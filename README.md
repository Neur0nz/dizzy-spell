# Dizzy Spell

(_This page was largely written by a human; development is agent-driven._)

**How is there no actually good alternative to voidtools' "Everything", or to PowerToys Run/Wox?**

That is the question I couldn't figure out. People have created Rustyfiles, Arke, Argus and others,
and while those are great, I often found myself wanting something else: a tool that answers "I want
to find X on my drive as fast as possible", given whatever I remember about X. Dizzy Spell is what I
ended up building.

Dizzy Spell is a file-name search for Windows 10+, Linux and Android, in the spirit of voidtools'
Everything. It needs no admin rights and no background service: download one file, run it, and start
typing. Or run the installer.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/search-dark.png">
  <img alt="The search window: the word report typed, and ten matching files with their folder, size and date" src="docs/images/search-light.png" width="1040">
</picture>

- **Instant.** Results update on every key. A search across 10 million names takes from a
  microsecond to about 2 ms on a desktop CPU (Intel i7-9700K), well inside one screen frame.
- **Always current.** The index follows changes on disk as they happen and is saved, so the
  next start is searchable straight away. A 20-million-entry index opens in about 0.3 s.
- **Small and respectful.** You choose how much memory it may use. A 20-million-entry Windows
  index fits in about 415 MB, and typing still paints in about 2.3 ms.

## What Dizzy Spell does

- **Learns from previous searches.** Results are weighted by what you chose before, among other
  things, so the likeliest ones can show above the rest.
- **Catches up without rereading the disk.** On Windows a restart reads the NTFS change journal and
  lists only the folders that changed while it was closed.
- **Searches inside files.** `content:budget` reads PDF, Word, Excel, PowerPoint, OpenDocument and
  plain text. Folders you choose are read ahead, so their files show as you type.
- **Helps with disk cleanup.** A map shows what fills the disk, and you can search it and clean up
  from it.
- **Has some nice extras.** `20% of 350` shows the answer, `>ping example.com` opens a terminal,
  `bluetooth` finds that page of the system's settings, `ps:` lists what is running and `kill:`
  closes it.
- **Works in the terminal.** `dizzy` searches as you type, with previews, and `dz proj` jumps to the
  folder you use most, zoxide style.
- **And much more.**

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

## Performance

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

## Download

Get the latest release from the [releases page](../../releases/latest). A few notes for each system:

- **Windows:** `DizzySpell-win-Setup.exe` installs the app and keeps it up to date, or each program
  is a single `.exe` to run from anywhere. They are not signed yet, so SmartScreen may warn about an
  unknown publisher the first time.
- **Linux:** on Fedora, `sudo dnf install ./dizzy-spell-linux-x86_64.rpm`. Anywhere else, unpack the
  tarball and run `./install.sh` (add `--dz` for the
  [folder jump](docs/guide/command-line.md#jumping-to-folders)): it puts the app and the
  `dizzy` command in `~/.local/bin` and Dizzy Spell in the applications menu, with no root, and
  `./install.sh --uninstall` takes them out again.
- **Android:** open `dizzy-spell-android-arm64.apk` on the phone, Android 8 or later.

## Contributing

Dizzy Spell is written in Rust with an [Iced](https://iced.rs) window. To build it, run the
checks, or find your way around the code, see [CONTRIBUTING.md](CONTRIBUTING.md). Report
security problems privately, as [SECURITY.md](SECURITY.md) explains.

## Licence

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your
option. The bundled IBM Plex fonts are under the [SIL Open Font License](crates/ui/fonts/LICENSE-OFL.txt),
and the patched copies of iced and winit in `vendor/` keep their own licences.
