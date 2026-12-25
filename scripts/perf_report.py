"""Run the wall-clock and memory baseline, or compare two runs of it.

Usage, from the repository root:
    python scripts/perf_report.py run [entries]     # perf core at `entries` (default 1M)
    python scripts/perf_report.py compare A.tsv B.tsv
    python scripts/perf_report.py hot A.tsv         # the slowest steps of one run
    python scripts/perf_report.py json A.tsv [OUT]  # an older run as a history record

`run` builds `crates/engine/examples/perf.rs`, runs `perf core` on a tree made from the real
tree at `/` frozen on the first run into `.timings/perf/source.src` (or `PERF_SOURCE`, a
folder or a file from `perf freeze`), saves the output to `.timings/perf/<sha>-<entries>.tsv` and
compares it with the newest earlier run of the same size, when there is one. It also saves
the run as a JSON record, `.timings/perf/<id>.json`, tagged with the machine id, commit, OS
and compiler (scripts/bench_record.py), which `scripts/bench_history.py` saves to the history
branch and compares with earlier runs of the same machine (docs/perf/history.md). Nothing is
pushed from here.

The numbers are wall clock on whatever machine runs them, so compare runs from one machine
only. Instruction counts that can gate a merge are in `scripts/bench_gate.py`; this is what
a person waits for, measured at sizes where the gate's small corpus says little.
"""

import glob
import os
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bench_record  # noqa: E402
from target import target_env  # noqa: E402

DIR = '.timings/perf'
FROZEN = f'{DIR}/source.src'
CARGO_ENV, TARGET = target_env()
EXAMPLE = os.path.join(TARGET, 'release', 'examples', 'perf')
# A change this large either way is worth a look. On a shared 4-core virtual machine, two runs
# of the same build differ by up to ~50% on steps under 30 ms, so smaller changes are noise.
NOTE = 0.5


def load(path):
    out = {}
    with open(path) as f:
        for line in f:
            parts = line.rstrip('\n').split('\t')
            if len(parts) == 3:
                try:
                    out[parts[0]] = (float(parts[1]), parts[2])
                except ValueError:
                    pass
    return out


def compare(a_path, b_path):
    a, b = load(a_path), load(b_path)
    rows = []
    for k, (vb, unit) in b.items():
        if k not in a or unit not in ('ms', 'MB'):
            continue
        va = a[k][0]
        if va < 0.5 and vb < 0.5:
            continue  # below a timer's resolution for this purpose
        change = (vb - va) / va if va else float('inf')
        rows.append((change, k, va, vb, unit))
    rows.sort()
    print(f'{"step":50} {"before":>10} {"after":>10}  change')
    for change, k, va, vb, unit in rows:
        if abs(change) >= NOTE:
            print(f'{k:50} {va:10.2f} {vb:10.2f}  {change:+.0%} {unit}')
    print(f'({len(rows)} steps compared; changes under {NOTE:.0%} not shown)')


def hot(path, n=25):
    r = load(path)
    times = sorted(((v, k) for k, (v, u) in r.items() if u == 'ms'), reverse=True)
    for v, k in times[:n]:
        print(f'{v:10.1f} ms  {k}')
    for k, (v, u) in r.items():
        if u == 'MB' and (k.startswith('mem.') or k.startswith('store.') or k == 'bytes.total'):
            print(f'{v:10.1f} MB  {k}')


def run(entries):
    subprocess.run(['cargo', 'build', '--release', '-p', 'engine', '--example', 'perf'],
                   check=True, env=CARGO_ENV)
    sha = subprocess.run(['git', 'rev-parse', '--short', 'HEAD'], capture_output=True,
                         text=True).stdout.strip() or 'nosha'
    os.makedirs(DIR, exist_ok=True)
    earlier = sorted(glob.glob(f'{DIR}/*-{entries}.tsv'), key=os.path.getmtime)
    path = f'{DIR}/{sha}-{entries}.tsv'
    # Runs compare only on one tree. The first run freezes `/` into FROZEN, and later runs read
    # it back, so the tree does not drift as the machine's files change.
    source = os.environ.get('PERF_SOURCE')
    if source is None:
        if not os.path.exists(FROZEN):
            subprocess.run([EXAMPLE, 'freeze', '/', FROZEN], stdout=subprocess.DEVNULL,
                           check=True)
        source = FROZEN
    cmd = [EXAMPLE, 'core', source, str(entries)]
    code, text, wall, peak = bench_record.run_measured(cmd, path)
    if code != 0:
        print(f'{EXAMPLE} exited with {code}')
        return code
    rec = record(text.splitlines(), entries, cmd, wall, peak)
    print(f'saved {path} and {bench_record.save(rec)} (machine {rec["machine"]})')
    hot(path, 12)
    earlier = [p for p in earlier if p != path]
    if earlier:
        print(f'\ncompared with {earlier[-1]}:')
        compare(earlier[-1], path)
    return 0


def record(lines, entries, cmd, wall=None, peak=None, utc=None):
    scenarios = bench_record.parse_text(lines)
    if wall is not None:
        bench_record.add_process(scenarios, wall, peak)
    return bench_record.make_record('perf-core', f'perf core {entries}', scenarios, 'release',
                                    cmd, utc=utc)


def to_json(tsv, out=None):
    """An older run's TSV as a record: its commit and entries from the file name
    (`<sha>-<entries>.tsv`), its time from the file's; the machine is this one's."""
    import datetime
    name = os.path.basename(tsv)[:-4]
    sha, _, entries = name.rpartition('-')
    utc = datetime.datetime.fromtimestamp(os.path.getmtime(tsv), datetime.timezone.utc)
    with open(tsv) as f:
        rec = record(f.read().splitlines(), entries, [EXAMPLE, 'core', '?', entries],
                     utc=utc.strftime('%Y-%m-%dT%H:%M:%SZ'))
    full = subprocess.run(['git', 'rev-parse', '-q', '--verify', sha + '^{commit}'],
                          capture_output=True, text=True).stdout.strip()
    rec.update(commit=full or sha, commit_short=sha, dirty=False)
    rec['id'] = f'{rec["utc"].replace("-", "").replace(":", "")}-{sha}-perf-core-{entries}'
    print(f'wrote {bench_record.save(rec, out)}')
    return 0


def main(argv):
    if not argv:
        print(__doc__)
        return 2
    if argv[0] == 'run':
        return run(int(argv[1]) if len(argv) > 1 else 1_000_000)
    if argv[0] == 'compare' and len(argv) == 3:
        compare(argv[1], argv[2])
        return 0
    if argv[0] == 'json' and len(argv) in (2, 3):
        return to_json(argv[1], argv[2] if len(argv) == 3 else None)
    if argv[0] == 'hot' and len(argv) == 2:
        hot(argv[1])
        return 0
    print(__doc__)
    return 2


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
