# Dizzy Spell

Find any file by name the moment you type it, on Windows, Linux and Android. This is its documentation, on
[the website](https://neur0nz.github.io/dizzy-spell/docs/) and in `docs/` alike. It is kept in step
with the code: if one disagrees with it, the document is wrong, so fix it.

**Using it**

| For | Read |
|---|---|
| Downloads, the first start, taking it out again | [Installing](guide/install.md) |
| Results, columns, folders to index, settings | [The window](guide/window.md), [keyboard shortcuts](guide/shortcuts.md) |
| Everything you can type | [Search syntax](guide/search-syntax.md), [sums and commands](guide/sums-and-commands.md), [system settings](guide/system-settings.md) |
| The text in documents | [Search inside files](guide/inside-files.md) |
| What fills the disk, what is running | [Disk space](guide/disk-space.md), [what is running](guide/processes.md) |
| `dizzy` in the terminal, `dz` to jump to folders | [The command line](guide/command-line.md) |
| A NAS, a second keyboard layout | [Network shares](guide/network-shares.md), [two keyboard layouts](guide/keyboard-layouts.md) |
| The index, history and settings on disk | [Where things are kept](guide/files.md) |

**How it works, and why**

| For | Read |
|---|---|
| The way from the disk to the screen, and what is settled | [How the parts fit together](architecture.md) |
| Why a search is fast, with a picture for each idea | [The algorithms](algorithms.md) |
| What searches cost, and how that is measured | [The results, and how to read them](perf/results.md) |
| What is indexed, and how places work | [What is indexed](design/what-is-indexed.md) |
| The query language | the top of [`crates/engine/src/query.rs`](../crates/engine/src/query.rs) |
| The saved index | the top of [`crates/index-core/src/store/mod.rs`](../crates/index-core/src/store/mod.rs) |
| Usage ranking and close matches | [Usage ranking](design/usage-ranking.md) |
| Search inside files | [Reading files for `content:`](design/search-inside-files.md) |
| Typing on the wrong keyboard layout | [Two layouts](design/two-layouts.md) |
| Colours, type, sizes and motion | [The design system](design/design-system.md) |
| What administrator rights are used for | the top of [`crates/ingest/src/admin/mod.rs`](../crates/ingest/src/admin/mod.rs) |

**Working on it**

| For | Read |
|---|---|
| Building, the crates, sending a change | [Contributing](../CONTRIBUTING.md) |
| What the checks guarantee | [The verification harness](verification/harness.md) |
| Measuring speed and memory | [Performance and memory tooling](perf/README.md), which leads to the rest of `perf/` |
| The Android app | [Its readme](../crates/android/README.md) |
| This website, and the diagrams in these pages | the top of [`scripts/site.py`](../scripts/site.py) and of [`scripts/diagrams.py`](../scripts/diagrams.py) |
| The patched dependencies | [What each patch is for](../vendor/README.md) |
