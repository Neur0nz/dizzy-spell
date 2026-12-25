#!/usr/bin/env python3
"""The licences of everything built into the released programs, as one text file.

    third_party.py [--target TRIPLE] [-o FILE]    # default: every target, to stdout
    third_party.py --self-test

The licences of most crates we link ask for their text to travel with the program, so the release
workflow puts this file beside the binaries, one per platform. It lists what `dizzy` and `dizzy-spell`
link (normal dependencies only: build tools and tests are not shipped) from `cargo tree`, takes
each crate's own LICENSE, COPYING and NOTICE files from where cargo unpacked it, and prints a text that several
crates share once. For a crate that ships no such file (iced's, for one) it uses the standard
text of the licence its manifest names, with the authors named there. The bundled fonts and
icons, and the C and C++ libraries kept in vendor/, are added at the end.

`deny.toml` decides which licences are allowed; this only reports them.
"""

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SHIPPED = ["cli", "dizzy-ui"]
# Not crates, so cargo does not know them.
ASSETS = [
    ("IBM Plex fonts", "OFL-1.1", ROOT / "crates/ui/fonts/LICENSE-OFL.txt"),
    ("Material Symbols (interface icons)", "Apache-2.0", ROOT / "LICENSE-APACHE"),
    ("Tesseract 5.5.6", "Apache-2.0", ROOT / "vendor/tesseract/LICENSE"),
    ("Leptonica 1.87.0", "BSD-2-Clause", ROOT / "vendor/leptonica/leptonica-license.txt"),
    ("Windows Terminal (contrast of text)", "MIT", ROOT / "vendor/iced_graphics/LICENSE-MICROSOFT"),
]
# Crates that ship no licence file, whose text is in another crate of the same repository.
SIBLINGS = {"alloc-stdlib": "alloc-no-stdlib"}
LICENCE_FILE = re.compile(r"^(licen[cs]e|copying|copyright|notice|unlicense)([-_.].*)?$", re.I)


def linked(target):
    """{(name, version)} of the crates the shipped programs link."""
    cmd = ["cargo", "tree", "--locked", "-e", "normal,no-proc-macro", "--prefix", "none",
           "-f", "{p}", "--target", target or "all"]
    for p in SHIPPED:
        cmd += ["-p", p]
    out = subprocess.check_output(cmd, cwd=ROOT, text=True)
    return {(m[1], m[2]) for m in re.finditer(r"^(\S+) v(\S+)", out, re.M)}


def packages():
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1"], cwd=ROOT, text=True))
    ours = set(meta["workspace_members"])
    return {(p["name"], p["version"]): p for p in meta["packages"] if p["id"] not in ours}


def texts(folder):
    """The licence files at the top of a crate's folder, line ends and outer blanks evened out."""
    found = []
    for f in sorted(folder.iterdir()):
        if f.is_file() and LICENCE_FILE.match(f.name):
            text = f.read_text(encoding="utf-8", errors="replace")
            found.append("\n".join(line.rstrip() for line in text.splitlines()).strip())
    return found


def standard_text(package):
    """The licence text for a crate that ships none, or [] where the licence asks for none."""
    licence = package["license"] or ""
    if "Apache-2.0" in licence:
        return [(ROOT / "LICENSE-APACHE").read_text(encoding="utf-8").strip()]
    if licence == "MIT":
        mit = (ROOT / "LICENSE-MIT").read_text(encoding="utf-8").strip()
        who = ", ".join(re.sub(r"\s*<[^>]*>", "", a) for a in package["authors"])
        holder = f"Copyright (c) {who or 'the ' + package['name'] + ' authors'}"
        return [re.sub(r"^Copyright .*$", lambda _: holder, mit, count=1, flags=re.M)]
    return []


def render(entries):
    """`entries`: (label, licence, [text]). Each different text once, under all it covers."""
    entries = sorted(entries, key=lambda e: e[0].lower())
    by_text = {}
    for label, _, found in entries:
        for t in dict.fromkeys(found):
            by_text.setdefault(t, []).append(label)
    out = ["Dizzy Spell includes the software and artwork below. Dizzy Spell itself is under",
           "MIT OR Apache-2.0 (LICENSE-MIT, LICENSE-APACHE).", ""]
    for label, licence, found in entries:
        out.append(f"{label}: {licence}" + ("" if found else " (ships no licence file)"))
    for t, labels in by_text.items():
        out += ["", "=" * 80, ", ".join(labels), "=" * 80, "", t]
    return "\n".join(out) + "\n"


def collect(target):
    known = packages()
    entries = []
    keys = [k for k in linked(target) if k in known]  # the rest are ours
    folders = {k[0]: Path(known[k]["manifest_path"]).parent for k in keys}
    for key in keys:
        p = known[key]
        folder = folders.get(SIBLINGS.get(key[0], key[0]))
        entries.append((f"{key[0]} {key[1]}", p["license"] or "see its licence file",
                        (texts(folder) if folder else []) or standard_text(p)))
    entries += [(name, licence, [path.read_text(encoding="utf-8").strip()])
                for name, licence, path in ASSETS]
    return entries


def self_test():
    text = render([("b 1", "MIT", ["same"]), ("a 1", "MIT", ["same", "other"]), ("c 1", "ISC", [])])
    assert text.count("\nsame\n") == 1, text
    assert "a 1, b 1" in text and "c 1: ISC (ships no licence file)" in text, text
    for name, want in [("LICENSE", 1), ("LICENSE-MIT.txt", 1), ("NOTICE", 1), ("licence.md", 1),
                       ("licenses.rs2", 0), ("README.md", 0)]:
        assert bool(LICENCE_FILE.match(name)) == bool(want), name
    print("ok")


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--target")
    ap.add_argument("-o", "--output", type=Path)
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args()
    if args.self_test:
        return self_test()
    text = render(collect(args.target))
    if args.output:
        args.output.write_text(text, encoding="utf-8", newline="\n")
    else:
        sys.stdout.write(text)


if __name__ == "__main__":
    main()
