#!/usr/bin/env python3
"""What vendor/ changes in the crates it patches: a diff from the published ones.

Usage, from the repository root:
    python scripts/vendor_diff.py                  # the files each crate changes, and how much
    python scripts/vendor_diff.py iced_winit       # one crate's whole diff

It downloads the version named in the crate's manifest from crates.io. To move the changes to
a new version, apply the diff to that one's source with `patch -p1`. What a copy leaves out of
the published crate (examples, tests) is named and not in the diff.
"""

import io
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import urllib.request

VENDOR = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), 'vendor')
# What `cargo package` adds to a crate, which no vendored copy keeps.
PACKAGED = {'Cargo.toml.orig', 'Cargo.lock', '.cargo_vcs_info.json'}


def files(folder):
    return {os.path.relpath(os.path.join(at, f), folder).replace(os.sep, '/')
            for at, _, names in os.walk(folder) for f in names}


def lay_out(name, into):
    """Puts the published crate in `into`/a and ours in `into`/b. Returns its version and what
    ours leaves out, which is then not in `a` either."""
    a, b = os.path.join(into, 'a'), os.path.join(into, 'b')
    shutil.copytree(os.path.join(VENDOR, name), b)
    with open(os.path.join(b, 'Cargo.toml'), 'rb') as f:
        version = tomllib.load(f)['package']['version']
    url = f'https://static.crates.io/crates/{name}/{name}-{version}.crate'
    with urllib.request.urlopen(url) as r, tarfile.open(fileobj=io.BytesIO(r.read())) as tar:
        tar.extractall(into, filter='data')
    os.rename(os.path.join(into, f'{name}-{version}'), a)
    left_out = files(a) - files(b)
    for path in left_out:
        os.remove(os.path.join(a, path))
    return version, sorted({topmost(p, files(b)) for p in left_out - PACKAGED})


def topmost(path, kept):
    """The highest folder of `path` that holds nothing of `kept`, or `path` itself."""
    parts = path.split('/')
    for n in range(1, len(parts)):
        folder = '/'.join(parts[:n])
        if not any(k.startswith(folder + '/') for k in kept):
            return folder
    return path


def show_diff(into, *args):
    sys.stdout.flush()
    # Exits 1 when there is a difference, as `diff` does.
    subprocess.run(['git', 'diff', '--no-index', '--no-prefix', '--no-renames', *args, 'a', 'b'],
                   cwd=into)


def main(argv):
    names = sorted(d for d in os.listdir(VENDOR) if os.path.isdir(os.path.join(VENDOR, d)))
    if argv and (len(argv) > 1 or argv[0] not in names):
        print(__doc__)
        return 2
    for name in argv or names:
        with tempfile.TemporaryDirectory() as tmp:
            version, left_out = lay_out(name, tmp)
            if argv:
                show_diff(tmp)
                continue
            print(f'{name} {version}' + (f', without {", ".join(left_out)}' if left_out else ''))
            show_diff(tmp, '--stat=100')
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
