---
name: release
description: Prepare a dizzy-spell release, from the changelog section and version bump to the tag. Use when asked to cut or prepare a release, or to write release notes or CHANGELOG.md.
---

# Release

Merging into `main` needs the maintainer's go-ahead, and publishing is theirs to start: that run of
`.github/workflows/release.yml` cannot be undone.

`CHANGELOG.md` is the record of what changed. The workflow makes each GitHub release's notes from
its version's section, through `scripts/release_notes.py notes vX.Y.Z`.

1. **List what to describe.** `scripts/release_notes.py prs` lists every pull request merged into
   `main` or `integration` that no released section cites. GitHub's "Generate release notes" sees
   only the squashed `integration` one.
2. **Write the section** for someone who uses the app: what they can now do or will notice, with
   numbers where they help, and the pull request numbers at the end of each entry. Leave out
   tests, benches, CI and internal refactors. Put a "Heads up" line under the version heading when
   the upgrade does something the person will see, such as rebuilding the index.
3. **Make the bump pull request.** Rename `[Unreleased]` to `[X.Y.Z] - YYYY-MM-DD`, start a new
   empty `[Unreleased]`, update the compare links at the bottom, and set the version in the root
   `Cargo.toml`. Check that `scripts/release_notes.py notes vX.Y.Z` prints the section.
4. **Check everything since the last release:** `scripts/check.py deep --base origin/main`.
5. **Rehearse it.** Run the workflow by hand on the branch with the new version
   (`gh api -X POST repos/Neur0nz/dizzy-spell/actions/workflows/release.yml/dispatches -f
   ref=integration`). It builds everything, installs, uses and removes each installer on a clean
   Windows, Fedora and Ubuntu, starts the Android app on an emulator (look at the picture among its
   artifacts), and publishes nothing.
6. **Merge into `main`, then the maintainer publishes:** Actions > release-build > Run workflow, on
   `main`, with "Publish this version" ticked (or a tag `vX.Y.Z` pushed on that commit). A Claude Code
   session on the web may neither push a tag nor make a release, and must not start that run instead.
   The workflow publishes only if the trials pass, makes the tag, then builds the website again. Open
   the site's download links afterwards.

   Never make the release on GitHub's own page. Releases here are immutable: once published they take
   no files, and the version number is used up even if the release is deleted. 0.5.0 was lost that way.
