#!/usr/bin/env python3
"""Release notes from CHANGELOG.md, and the pull requests a release has to describe.

    release_notes.py notes v0.4.0     # the GitHub release body for v0.4.0, to stdout
    release_notes.py prs [v0.4.0]     # PRs merged since that tag (default: the newest
                                      # version in CHANGELOG.md), to draft [Unreleased] from

`notes` prints the version's section of CHANGELOG.md, then which file to download for which
system and the compare link from the changelog's link list. It exits 1 if the changelog has no
section for the version. The release workflow uses it for the release body.

`prs` exists because most work merges into `integration` and reaches `main` as one squashed
pull request, so GitHub's "Generate release notes" (and anything reading main's commits)
sees only that one. It asks GitHub (through `gh api`) for every pull request merged into
`main` or `integration` since two hours before the tag's commit, leaving out the
integration-to-main, version bump and merge-back ones and those a released section already
cites. The two hours catch work merged into `integration` while the release was being cut;
a squashed release has no ancestry to tell those apart.
"""

import datetime
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHANGELOG = ROOT / "CHANGELOG.md"
REPO = "Neur0nz/dizzy-spell"

# Pull requests that move work between branches rather than change the app.
BOOKKEEPING = re.compile(r"^release:|integration into main|^Merge main|back into integration", re.I)

# As the release workflow names them.
DOWNLOADS = """### Downloads

| For | File |
|---|---|
| Windows 10 and later | `DizzySpell-win-Setup.exe`, which keeps itself up to date |
| Fedora | `dizzy-spell-linux-x86_64.rpm` |
| Other Linux, x86-64 | `dizzy-spell-linux-x86_64.tar.gz`, with an `install.sh` |
| Android 8 and later | `dizzy-spell-android-arm64.apk` |

The other files are the programs one by one, and what the Windows updater reads.
[Installing](https://neur0nz.github.io/dizzy-spell/docs/guide/install.html) says more."""

HEADING = re.compile(r"^## \[([^\]]+)\]")
LINK = re.compile(r"^\[([^\]]+)\]:\s*(\S+)\s*$")


def sections(text):
    """{version: body} for each `## [version]` heading, and {version: url} from the links."""
    bodies, links, current = {}, {}, None
    for line in text.splitlines():
        m = HEADING.match(line)
        if m:
            current = m.group(1)
            bodies[current] = []
            continue
        m = LINK.match(line)
        if m:
            links[m.group(1)] = m.group(2)
            current = None
            continue
        if current is not None:
            bodies[current].append(line)
    return {v: "\n".join(b).strip() for v, b in bodies.items()}, links


def notes(tag, text):
    version = tag[1:] if tag.startswith("v") else tag
    bodies, links = sections(text)
    if version not in bodies or not bodies[version]:
        return None
    out = [bodies[version], "", DOWNLOADS]
    url = links.get(version, "")
    if "/compare/" in url:
        out += ["", f"**Full changelog:** {url}"]
    return "\n".join(out) + "\n"


def gh(path):
    return json.loads(subprocess.check_output(["gh", "api", path], text=True))


def cited(body):
    return {int(n) for n in re.findall(r"#(\d+)", body)}


def prs(tag, text):
    bodies, _ = sections(text)
    if tag is None:
        tag = "v" + next(v for v in bodies if v != "Unreleased")
    released = set().union(*(cited(b) for v, b in bodies.items() if v != "Unreleased"))
    drafted = cited(bodies.get("Unreleased", ""))
    cut = gh(f"repos/{REPO}/commits/{tag}")["commit"]["committer"]["date"]
    cut = datetime.datetime.fromisoformat(cut.replace("Z", "+00:00"))
    since = cut - datetime.timedelta(hours=2)
    found = []
    for base in ("main", "integration"):
        page = 1
        while True:
            batch = gh(f"repos/{REPO}/pulls?state=closed&base={base}&sort=updated"
                       f"&direction=desc&per_page=100&page={page}")
            for p in batch:
                if not p["merged_at"]:
                    continue
                merged = datetime.datetime.fromisoformat(p["merged_at"].replace("Z", "+00:00"))
                if (merged > since and p["number"] not in released
                        and not BOOKKEEPING.search(p["title"])):
                    found.append((p["number"], base, p["title"]))
            updated = [p["updated_at"] for p in batch]
            if len(batch) < 100 or min(updated) < since.isoformat().replace("+00:00", "Z"):
                break
            page += 1
    print(f"Merged since {tag} ({cut:%Y-%m-%d %H:%M} UTC) and not in a released section:")
    for number, base, title in sorted(found):
        mark = "\t(in [Unreleased])" if number in drafted else ""
        print(f"#{number}\t{base}\t{title}{mark}")


def main(argv):
    text = CHANGELOG.read_text(encoding="utf-8")
    if len(argv) == 2 and argv[0] == "notes":
        body = notes(argv[1], text)
        if body is None:
            print(f"CHANGELOG.md has no section for {argv[1]}", file=sys.stderr)
            return 1
        sys.stdout.write(body)
        return 0
    if argv and argv[0] == "prs" and len(argv) <= 2:
        prs(argv[1] if len(argv) == 2 else None, text)
        return 0
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
