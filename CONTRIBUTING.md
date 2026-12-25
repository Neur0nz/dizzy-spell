# Contributing to Dizzy Spell

Thanks for looking. This page covers building from source, running the checks, and finding
your way around the code. For what the tool does and how to use it, see the
[README](README.md).

## Build

The toolchain is pinned in `rust-toolchain.toml`; rustup installs it on the first cargo call.

```
cargo build --release -p dizzy-ui -p cli
```

gives `target/release/dizzy-spell` (the window) and `target/release/dizzy` (the command
line). On Linux the window needs the usual X11/Wayland development libraries (for example
`libxkbcommon-x11-0`).

## Checks

`scripts/check.py` runs the checks in tiers, each including the one before:

| When | Run |
|---|---|
| Each edit | `cargo check -p <crate>` and the tests for the code you touched, e.g. `cargo test -p index-core --lib rows::` |
| Before each commit you push | `python scripts/check.py fast` (about a minute) |
| Once per pull request, when it is ready | `python scripts/check.py gate` |
| Before a release, or nightly | `python scripts/check.py deep` |

Steps run only when the branch changes a file they check; `check.py list` says what each step
checks and what wakes it, and `--all` runs them all. Always pass `-p <crate>` to cargo: a bare
`cargo test` at the root skips the window crate. `scripts/ptest.py` runs test binaries side by side,
or every test from one queue through cargo-nextest when it is installed.
[CLAUDE.md](CLAUDE.md) has the habits that keep the wait short,
[.claude/rules/build-config.md](.claude/rules/build-config.md) says why the toolchain is pinned, and
[docs/verification/harness.md](docs/verification/harness.md) says what the checks guarantee.

## Layout

| Crate | What |
|---|---|
| `crates/index-core` | The index: rows, filters, the saved format, memory limits |
| `crates/index-names` | The name side of the index: folding, the dictionary, the scan kernels |
| `crates/index-cell` | The lock-free cell that hands index snapshots to readers (alone so loom and Miri build only it) |
| `crates/ingest` | The parallel walker, the change watcher, the NTFS journal catch-up, network shares |
| `crates/engine` | The one API the clients use: queries, settings, usage ranking |
| `crates/cli` | The `dizzy` command line, and its search as you type in the terminal (`src/tui`) |
| `crates/appcore` | What the window does, without a toolkit: shared by the desktop and Android apps and the terminal |
| `crates/ui` | The Iced window (kept out of `default-members`, so core work never builds it) |
| `crates/preview` | Decoders for the preview pane: PDF, spreadsheets, documents, archives, hex |
| `crates/content` | Search inside files: document text read by helper processes |
| `crates/filetext` | What the preview and search inside files read alike: encodings, Office text |
| `crates/android` | The Android app's shared library |
| `crates/mft` | Every file of an NTFS drive from its master file table, for `ingest`'s elevated helper |
| `crates/smbwalk` | The app's own SMB2/3 client for listing Windows shares |
| `crates/procs` | The running programs: reads, closes and ends them, and finds which hold a file open (Linux, Windows) |
| `crates/oskit` | What several crates ask of the operating system: folders, mounts, paths |
| `crates/testkit`, `crates/faultfs` | Shared test helpers; a FUSE file system that injects read faults (Linux) |

The command line, the window and `appcore` all use `engine` as their API into the index; the core
crates never depend on the window.

## Docs

[docs/architecture.md](docs/architecture.md) follows a file name from the disk to the screen: read it
first. [docs/README.md](docs/README.md) lists the rest, all kept in step with the code, and
[docs/perf/README.md](docs/perf/README.md) says how to run the benchmarks on Linux and Windows. The
website shows the same pages: `python3 scripts/site.py build` makes it, and checks every link. A new
page goes in [docs/SUMMARY.md](docs/SUMMARY.md) too, and a diagram in `scripts/diagrams.py`.

## Before you start

- **Bugs**: open an issue with the bug form. A file tree or a saved index that shows it helps
  most; check crash logs for folder names you would rather not share before attaching them.
- **Small fixes** (typos, docs, an obvious bug): send a pull request straight away.
- **Anything larger** (a new feature, a new dependency, a change to the saved index format or
  the search syntax): open an issue or a discussion first, so we can agree on the shape before
  you spend time on it. Pull requests for large unannounced changes may be closed.
- **Security problems**: never in a public issue. See [SECURITY.md](SECURITY.md).

Everyone taking part follows the [code of conduct](CODE_OF_CONDUCT.md).

## Pull requests

Fork the repository, work on a branch, and open a pull request against `integration` (not
`main`: `main` gets `integration` in one squashed merge per batch). Keep each pull request to
one change. Run `python scripts/check.py fast` before you push and say in the pull request
what you ran; a maintainer runs the gate tier before merging, because it needs FUSE, Miri and
cross-compilation targets you may not have. A change about build or test speed should include
the output of `scripts/waits.py`.

CI runs the fast tier, `cargo deny` (advisories, licences, sources), a spell check and a
workflow linter on every pull request. Please do not edit `CHANGELOG.md`; the release pull
request writes it from the merged pull requests.

### New dependencies

Each new crate is code we ship and must keep patched. Say in the pull request why it is
needed and what it adds to the build. It must pass `cargo deny check` (`deny.toml` lists the
licences we accept). The core crates (`index-core`, `index-names`, `index-cell`, `ingest`,
`engine`) must never depend on the window crate.

### AI-assisted contributions

You may use AI tools. You are the author of what you submit: read and understand every line,
be able to explain it in review, and make sure it is yours to license. Say in the pull request
if a tool wrote a substantial part. Large generated changes nobody has read, and issues or
reviews written by a bot without a person checking them, will be closed.

The repository's own `CLAUDE.md` and `.claude/` hold the rules the maintainers' coding agents
follow; they are also a good summary of how checks are run here.

## Licence

Dizzy Spell is licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT](LICENSE-MIT), at your option. Unless you say otherwise, any contribution you submit for
inclusion is licensed the same way, without any additional terms or conditions.
