# The documents

Kept in step with the code. If one disagrees with it, the document is wrong: fix it.

**Using it**

| For | Read |
|---|---|
| The window, the command line, the search syntax, where files are kept | [guide.md](guide.md) |

**Working on it**

| For | Read |
|---|---|
| Building, the crates, sending a change | [../CONTRIBUTING.md](../CONTRIBUTING.md) |
| How the parts fit together, and what is settled | [architecture.md](architecture.md) |
| What the checks guarantee | [verification/harness.md](verification/harness.md) |
| Measuring speed and memory | [perf/README.md](perf/README.md), which leads to the rest of `perf/` |
| The Android app | [../crates/android/README.md](../crates/android/README.md) |
| The patched dependencies | [../vendor/README.md](../vendor/README.md) |

**How a part works, and why**

| For | Read |
|---|---|
| What is indexed, and how places work | [design/what-is-indexed.md](design/what-is-indexed.md) |
| The query language | the top of [`crates/engine/src/query.rs`](../crates/engine/src/query.rs) |
| The saved index | the top of [`crates/index-core/src/store/mod.rs`](../crates/index-core/src/store/mod.rs) |
| Usage ranking and close matches | [design/usage-ranking.md](design/usage-ranking.md) |
| Search inside files | [design/search-inside-files.md](design/search-inside-files.md) |
| Typing on the wrong keyboard layout | [design/two-layouts.md](design/two-layouts.md) |
| Colours, type, sizes and motion | [design/design-system.md](design/design-system.md) |
| What administrator rights are used for | the top of [`crates/ingest/src/admin/mod.rs`](../crates/ingest/src/admin/mod.rs) |
