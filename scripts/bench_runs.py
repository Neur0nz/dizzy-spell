#!/usr/bin/env python3
"""Run a benchmark several times, each in a fresh process, and print the median of every
number it printed. See docs/perf/benches.md.

    python scripts/bench_runs.py [--runs 3] [--pause 3] [--keep DIR] [--range]
                                 [--pool NAME] [--json FILE [--suite S] [--profile P]] -- command [args...]
    python scripts/bench_runs.py [--range] [--pool NAME] --merge run1.txt run2.txt ...
    python scripts/bench_runs.py --self-test

The benchmark examples print lines of text and numbers (`name<TAB>value<TAB>unit`, or a row
per query). The runs are lined up line by line: two lines match when they are the same with
their numbers left out, counting repeats in order (the third `name e ...` line of one run with
the third of the next). Each number is replaced by its median over the runs, written with as
many decimals as the first run wrote, so the output has the shape of one run and
`scripts/perf_report.py compare` reads it.

- `--range` writes each number as `median[min..max]` instead, for a person to read.
- `--keep DIR` saves each run's output as DIR/run-<k>.txt.
- `--pause` waits that many seconds between runs (default 3), so that one run's writes and
  background threads do not land in the next.
- `--merge` takes runs already saved, one file per run, in place of a command: for an A/B
  whose builds run alternating (A, B, A, B, ...) from a shell loop, so that a drift of the
  machine's load lands on both sides (docs/perf/memory.md). Files saved by Windows
  PowerShell (UTF-16) are read too.
- `--pool NAME` (repeatable) pools the samples of the lines whose first field is NAME, the
  numbers from their third field on, over every run, and prints `NAME.pooled` with the p50,
  p95, p99 and max of all of them (nearest rank): `--pool typing` gives paged_bench's typing
  percentiles over every keystroke of every run, where `typing.paint` is one pass's.
- `--json FILE` also writes the runs as one history record (scripts/bench_record.py): the
  median of each metric, its range over the runs, the process's wall time and peak memory,
  tagged with the machine id (`DIZZY_MACHINE`), commit, OS and compiler, for
  scripts/bench_history.py (docs/perf/history.md). `--suite` names what ran (default: the
  program and its arguments that are not paths); `--profile` the cargo profile (default: from
  the program's path, `target/<profile>/examples/...`).

Lines with a number of 1 or more that moved by more than half its median between runs are
listed on stderr as noisy, the ten worst first: compare those only with care. A line that appears in some runs and not in
others is written from the first run and listed on stderr. Exit code: the first failing
run's, after the others ran.
"""

import math
import os
import re
import statistics
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bench_record  # noqa: E402

NUM = re.compile(r'^[-+]?(\d+\.?\d*|\.\d+)([eE][-+]?\d+)?$')
SPLIT = re.compile(r'([\s,:{}()=\[\]]+)')
NOISY = 0.5
# The noisiest lines listed on stderr.
SHOW = 10


def tokens(line):
    """The line cut into pieces; numbers stand alone, separators are kept."""
    return SPLIT.split(line)


def shape(parts):
    return ''.join('#' if NUM.match(p) else p for p in parts)


def decimals(s):
    return len(s.split('.', 1)[1]) if '.' in s and 'e' not in s.lower() else 0


def merge(runs, show_range=False):
    """`runs`: the output of each run as a list of lines. Returns (lines, noisy, missing)."""
    tables = []
    for lines in runs:
        seen, table = {}, {}
        for line in lines:
            parts = tokens(line)
            key = shape(parts)
            n = seen.get(key, 0)
            seen[key] = n + 1
            table[(key, n)] = parts
        tables.append(table)
    out, noisy, missing = [], [], []
    seen = {}
    for line in runs[0] if runs else []:
        parts = tokens(line)
        key = shape(parts)
        n = seen.get(key, 0)
        seen[key] = n + 1
        all_parts = [t.get((key, n)) for t in tables]
        present = [p for p in all_parts if p is not None]
        if len(present) < len(tables):
            missing.append(line)
        merged, spread = [], 0.0
        for i, p in enumerate(parts):
            if not NUM.match(p):
                merged.append(p)
                continue
            vals = [float(q[i]) for q in present]
            med = statistics.median(vals)
            lo, hi = min(vals), max(vals)
            # Below 1 (in whatever unit) a difference is rounding, not noise.
            if med and max(abs(lo), abs(hi)) >= 1:
                spread = max(spread, (hi - lo) / abs(med))
            d = decimals(p)
            fmt = (lambda v: f'{v:.{d}f}')
            merged.append(f'{fmt(med)}[{fmt(lo)}..{fmt(hi)}]' if show_range and len(vals) > 1 else fmt(med))
        if spread > NOISY:
            noisy.append((spread, line))
        out.append(''.join(merged))
    return out, noisy, missing


def percentile(sorted_vals, q):
    """Nearest rank: the smallest sample with at least q of all samples at or below it."""
    if not sorted_vals:
        return float('nan')
    return sorted_vals[max(0, math.ceil(q * len(sorted_vals)) - 1)]


def pooled(runs, name):
    """The `NAME.pooled` line over the samples of every run's NAME lines, or None."""
    vals = []
    for lines in runs:
        for line in lines:
            f = line.split('\t')
            if f[0] == name:
                vals += [float(t) for x in f[2:] for t in x.split() if NUM.match(t)]
    if not vals:
        return None
    vals.sort()
    p = [f'p{int(q * 100)} {percentile(vals, q):.2f}' for q in (0.5, 0.95, 0.99)]
    return '\t'.join([f'{name}.pooled', *p, f'max {vals[-1]:.2f}',
                      f'over {len(vals)} samples in {len(runs)} runs'])


def self_test():
    runs = [
        ['name\te\t5.11\t47', 'name\te\t9.00\t47', 'typing.paint\tp50 2.71\tp95 8.46', 'open_ms\t5082.9',
         'pager\tPagerStats { hits: 10, misses: 2 }', 'only here\t1'],
        ['name\te\t6.53\t47', 'name\te\t11.00\t47', 'typing.paint\tp50 2.59\tp95 9.00', 'open_ms\t1521.2',
         'pager\tPagerStats { hits: 12, misses: 2 }'],
        ['name\te\t4.00\t47', 'name\te\t10.00\t47', 'typing.paint\tp50 2.10\tp95 8.00', 'open_ms\t1788.8',
         'pager\tPagerStats { hits: 11, misses: 2 }'],
    ]
    out, noisy, missing = merge(runs)
    assert out == ['name\te\t5.11\t47', 'name\te\t10.00\t47', 'typing.paint\tp50 2.59\tp95 8.46',
                   'open_ms\t1788.8', 'pager\tPagerStats { hits: 11, misses: 2 }', 'only here\t1'], out
    assert [l for _, l in noisy] == ['open_ms\t5082.9'], noisy
    assert missing == ['only here\t1'], missing
    out, _, _ = merge(runs, show_range=True)
    assert out[0] == 'name\te\t5.11[4.00..6.53]\t47[47..47]', out[0]
    assert merge([]) == ([], [], [])
    assert percentile([1, 2, 3, 4], 0.5) == 2 and percentile([1, 2, 3, 4], 0.99) == 4
    assert percentile(list(range(1, 101)), 0.95) == 95
    typed = [['typing\tword\tper keystroke ms', 'typing\tconfig\t1.00 2.00 3.00'],
             ['typing\tconfig\t4.00 5.00 6.00', 'typing\tIMG_2019\t7.00']]
    assert pooled(typed, 'typing') == \
        'typing.pooled\tp50 4.00\tp95 7.00\tp99 7.00\tmax 7.00\tover 7 samples in 2 runs', \
        pooled(typed, 'typing')
    assert pooled(typed, 'nothing') is None
    import tempfile
    with tempfile.TemporaryDirectory() as d:
        for name, enc in (('ps.txt', 'utf-16'), ('sh.txt', 'utf-8')):
            with open(os.path.join(d, name), 'w', encoding=enc) as f:
                f.write('open_ms\t1521.2\n')
            assert read_run(os.path.join(d, name)) == ['open_ms\t1521.2'], name
    print('bench_runs self-test: ok')


def read_run(path):
    """A saved run's lines, whatever encoding the shell that saved it wrote."""
    with open(path, 'rb') as f:
        raw = f.read()
    if raw.startswith((b'\xff\xfe', b'\xfe\xff')):
        return raw.decode('utf-16').splitlines()
    return raw.decode('utf-8-sig', errors='replace').splitlines()


def merged_files(argv):
    """`--merge`: the runs saved in the files after it, merged as if this script ran them."""
    at = argv.index('--merge')
    files = argv[at + 1:]
    if not files:
        print(__doc__, file=sys.stderr)
        return 2
    opts = argv[:at]
    runs = [read_run(f) for f in files]
    out, noisy, missing = merge(runs, '--range' in opts)
    for line in out:
        print(line)
    for k, o in enumerate(opts):
        if o == '--pool' and k + 1 < len(opts):
            line = pooled(runs, opts[k + 1])
            if line:
                print(line)
    for spread, line in sorted(noisy, reverse=True)[:SHOW]:
        print(f'noisy ({spread:.0%} of the median between runs): {line}', file=sys.stderr)
    for line in missing:
        print(f'not in every run: {line}', file=sys.stderr)
    return 0


def main(argv):
    if argv == ['--self-test']:
        self_test()
        return 0
    if '--merge' in argv:
        return merged_files(argv)
    runs, pause, keep, show_range = 3, 3.0, None, False
    pools, json_out, suite, profile = [], None, None, None
    if '--' not in argv:
        print(__doc__, file=sys.stderr)
        return 2
    i = argv.index('--')
    opts, cmd = argv[:i], argv[i + 1:]
    k = 0
    while k < len(opts):
        o = opts[k]
        if o == '--runs':
            runs = int(opts[k + 1]); k += 2
        elif o == '--pause':
            pause = float(opts[k + 1]); k += 2
        elif o == '--keep':
            keep = opts[k + 1]; k += 2
        elif o == '--range':
            show_range = True; k += 1
        elif o == '--pool':
            pools.append(opts[k + 1]); k += 2
        elif o == '--json':
            json_out = opts[k + 1]; k += 2
        elif o == '--suite':
            suite = opts[k + 1]; k += 2
        elif o == '--profile':
            profile = opts[k + 1]; k += 2
        else:
            print(f'unknown option {o}\n{__doc__}', file=sys.stderr)
            return 2
    if not cmd or runs < 1:
        print(__doc__, file=sys.stderr)
        return 2
    if keep:
        os.makedirs(keep, exist_ok=True)
    outputs, code, per_run = [], 0, []
    for r in range(runs):
        if r:
            time.sleep(pause)
        try:
            rc, text, wall, peak = bench_record.run_measured(
                cmd, os.path.join(keep, f'run-{r + 1}.txt') if keep else None)
        except OSError as e:
            print(f'cannot run {cmd[0]}: {e}', file=sys.stderr)
            return 127
        if rc != 0:
            print(f'run {r + 1} exited with {rc}', file=sys.stderr)
            code = code or rc
        outputs.append(text.splitlines())
        if json_out:
            per_run.append(bench_record.add_process(
                bench_record.parse_text(outputs[-1]), wall, peak))
        print(f'run {r + 1}/{runs} done', file=sys.stderr)
    out, noisy, missing = merge(outputs, show_range)
    out += [x for x in (pooled(outputs, n) for n in pools) if x]
    for line in out:
        print(line)
    if json_out:
        med, rng = bench_record.median_records(per_run)
        for n in pools:
            line = pooled(outputs, n)
            if line:
                med.update(bench_record.parse_text([line]))
        rec = bench_record.make_record('bench-runs', suite or bench_record.suite_of(cmd), med,
                                       profile or bench_record.profile_of(cmd), cmd, runs, rng)
        print(f'saved {bench_record.save(rec, json_out)} (machine {rec["machine"]})',
              file=sys.stderr)
    noisy.sort(reverse=True)
    for spread, line in noisy[:SHOW]:
        print(f'noisy ({spread:.0%} of the median between runs): {line}', file=sys.stderr)
    if len(noisy) > SHOW:
        print(f'... and {len(noisy) - SHOW} more noisy lines', file=sys.stderr)
    for line in missing:
        print(f'not in every run: {line}', file=sys.stderr)
    return code


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
