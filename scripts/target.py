"""Where this checkout's cargo builds go, for every script that builds something or runs what
was built."""

import functools
import itertools
import os
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


@functools.lru_cache(maxsize=None)
def _shared():
    """The CARGO_TARGET_DIR that this linked git worktree must not use, or None.

    Worktrees that share one target directory overwrite each other's binaries, so a script can
    run another checkout's code (seen 2026-12-04 with dizzy-ui)."""
    shared = os.environ.get('CARGO_TARGET_DIR')
    if not shared or os.path.abspath(shared).startswith(ROOT + os.sep):
        return None
    git_dir, common = (os.path.abspath(os.path.join(ROOT, subprocess.run(
        ['git', 'rev-parse', a], cwd=ROOT, capture_output=True, text=True).stdout.strip()))
        for a in ('--git-dir', '--git-common-dir'))
    if git_dir == common:
        return None
    print(f"this is a linked worktree: building in {os.path.join(ROOT, 'target')}, not in the "
          f'shared CARGO_TARGET_DIR {shared}', file=sys.stderr)
    return shared


def target_env():
    """The environment to run cargo with, and the target directory it then builds in. That is
    `target/`, or CARGO_TARGET_DIR where it is set and safe (see `_shared`)."""
    env = dict(os.environ)
    if _shared():
        env['CARGO_TARGET_DIR'] = os.path.join(ROOT, 'target')
    return env, env.get('CARGO_TARGET_DIR') or 'target'


def temp_dir(prefix):
    """A new temporary folder for tests to make theirs in. Digits tell it from others, not the
    letters of `tempfile.mkdtemp`: the index holds the folders above its root too, and a test
    that searches for `cv` found one more name whenever those letters were in it. Few of them: a
    socket's whole path has to fit in 108 bytes, and the tests' folders come after this."""
    for n in itertools.count():
        path = os.path.join(tempfile.gettempdir(), f'{prefix}{os.getpid()}-{n}')
        try:
            os.mkdir(path, 0o700)
            return path
        except FileExistsError:
            pass
