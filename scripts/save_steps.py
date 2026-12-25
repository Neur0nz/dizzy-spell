#!/usr/bin/env python3
"""What each step of a first index's save held: the most commit and resident memory sampled,
and the page faults taken, from `nas_store`'s `MEM_TRACE` file and the `DIZZY_PHASES=trace`
lines it printed on stderr. See docs/perf/build-memory.md.

    python scripts/save_steps.py <mem-trace> <stderr-file>

Prints, for each step (a line `phase.save.<step>`, its start and its end; the parts of a
step, `save.<step>.<part>`, are left out), lines `bench_runs.py` lines up:

    step.<step>.secs     the step's wall time
    step.<step>.commit   the most commit sampled in it, MB (VmData on Linux, private bytes on
                         Windows)
    step.<step>.rss      the most resident memory sampled in it, MB
    step.<step>.faults   the page faults taken in it

The trace is sampled every 10 ms, so a step shorter than that, or a peak that lasts less, can
be missed.
"""

import sys


def steps(path):
    """Each step's name, start and end, in order."""
    out = []
    raw = open(path, 'rb').read()
    text = raw.decode('utf-16') if raw[:2] in (b'\xff\xfe', b'\xfe\xff') else raw.decode('utf-8', 'replace')
    for line in text.splitlines():
        f = line.strip().split('\t')
        name = f[0].split('.')
        if len(f) == 3 and name[:2] == ['phase', 'save'] and len(name) == 3:
            out.append((name[2], float(f[1]), float(f[2])))
    return out


def trace(path):
    rows = []
    for line in open(path, encoding='utf-8', errors='replace'):
        f = line.split()
        if len(f) >= 4:
            rows.append((float(f[0]), int(f[1]), int(f[2]), int(f[3])))
    return rows


def main(argv):
    if len(argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    samples = trace(argv[1])
    found = steps(argv[2])
    if not found:
        print('no phase.save lines: run with DIZZY_PHASES=trace', file=sys.stderr)
        return 1
    for name, t0, t1 in found:
        inside = [s for s in samples if t0 <= s[0] <= t1]
        before = [s for s in samples if s[0] <= t0]
        after = [s for s in samples if s[0] >= t1]
        print(f'step.{name}.secs\t{t1 - t0:.2f}')
        if not inside:
            continue
        print(f'step.{name}.commit\t{max(s[1] for s in inside) / 1e6:.1f}\tMB')
        print(f'step.{name}.rss\t{max(s[3] for s in inside) / 1e6:.1f}\tMB')
        # Faults from the last sample at or before the start to the first at or after the end.
        f0 = (before[-1] if before else inside[0])[2]
        f1 = (after[0] if after else inside[-1])[2]
        print(f'step.{name}.faults\t{f1 - f0}')
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv))
