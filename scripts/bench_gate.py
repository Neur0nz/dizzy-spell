"""The benchmark gate: instruction counts of fixed work, compared with a committed baseline.

Usage, from the repository root:
    python scripts/bench_gate.py            # compare; exit 1 on a regression
    python scripts/bench_gate.py --update   # rewrite bench/baseline.json from this run
    python scripts/bench_gate.py --json RUN.json   # also save the run as a history record

Each scenario of `examples/gate_bench.rs` runs under callgrind with counting switched on only
inside its `measure_*` function. Instruction counts do not move with machine load, so a small
threshold is meaningful where wall-clock times on a shared machine are not. They do move with
the compiler and the CPU features the code dispatches on, so the baseline records both and the
gate only warns, without failing, when either differs.

`--json` writes the counts as one record (scripts/bench_record.py: machine id, commit, OS,
compiler) for scripts/bench_history.py to save and compare (docs/perf/history.md).

What counts cannot see: memory bandwidth, cache misses, frequency, threads waking. Those are
for the wall-clock examples on a quiet machine.
"""

import json
import os
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bench_record  # noqa: E402
from target import target_env  # noqa: E402

BASELINE = 'bench/baseline.json'
# Built in profile `gate` (release without LTO, 16 codegen units), which the gate's tests have
# built index-core in already. Until 2026-12-06 it was `--release` (fat LTO, one codegen unit):
# a 50 s build on one core, most of the step's 58 s. Counts catch a regression between commits
# in either profile; they are not the shipped binary's counts.
PROFILE = 'gate'
CARGO_ENV, TARGET = target_env()
EXAMPLE = os.path.join(TARGET, PROFILE, 'examples', 'gate_bench')
# A scenario fails the gate above this growth. Improvements beyond it are reported, so the
# baseline can be refreshed and keep its ratchet.
THRESHOLD = 0.02


def run(cmd, **kw):
    return subprocess.run(cmd, check=True, capture_output=True, text=True, **kw)


def environment():
    rustc = run(['rustc', '--version']).stdout.strip()
    flags = ''
    try:
        with open('/proc/cpuinfo') as f:
            for line in f:
                if line.startswith('flags'):
                    have = set(line.split(':', 1)[1].split())
                    flags = ','.join(x for x in ('avx2', 'bmi1', 'popcnt', 'avx512f') if x in have)
                    break
    except OSError:
        pass
    return {'rustc': rustc, 'cpu_flags': flags, 'profile': PROFILE}


def count(scenario):
    with tempfile.TemporaryDirectory() as d:
        out = os.path.join(d, 'cg.out')
        r = run(['valgrind', '--tool=callgrind', '--toggle-collect=*measure_*',
                 f'--callgrind-out-file={out}', EXAMPLE, scenario])
        result = r.stdout.strip()
        with open(out) as f:
            m = re.search(r'^summary:\s+(\d+)', f.read(), re.M)
    return int(m.group(1)), result


def main():
    update = '--update' in sys.argv
    out = sys.argv[sys.argv.index('--json') + 1] if '--json' in sys.argv[:-1] else None
    run(['cargo', 'build', '--profile', PROFILE, '-p', 'index-core', '--example', 'gate_bench'],
        env=CARGO_ENV)
    scenarios = run([EXAMPLE, 'list']).stdout.split()
    env = environment()
    # Callgrind runs one thread, and counts do not move with load, so the scenarios run side
    # by side: 12.5 s one after the other on 2026-12-06, bounded by the slowest (3 s).
    with ThreadPoolExecutor(max_workers=max(1, min(len(scenarios), os.cpu_count() or 1))) as ex:
        now = {s: {'instructions': ir, 'result': result}
               for s, (ir, result) in zip(scenarios, ex.map(count, scenarios))}
    if out:
        rec = bench_record.make_record(
            'bench-gate', 'gate_bench', {s: {'instructions': v['instructions']}
                                         for s, v in now.items()}, PROFILE, [EXAMPLE])
        rec['cpu_flags'] = env['cpu_flags']
        print(f'saved {bench_record.save(rec, out)} (machine {rec["machine"]})')
    if update or not os.path.exists(BASELINE):
        os.makedirs(os.path.dirname(BASELINE), exist_ok=True)
        with open(BASELINE, 'w') as f:
            json.dump({'environment': env, 'scenarios': now}, f, indent=2, sort_keys=True)
            f.write('\n')
        for s, v in now.items():
            print(f'{s:10} {v["instructions"]:>14,}  (baseline written)')
        return 0
    with open(BASELINE) as f:
        base = json.load(f)
    if base['environment'] != env:
        print(f'warning: baseline from {base["environment"]}, this run {env}; '
              'counts are not comparable, so nothing fails. Refresh with --update.')
    failed = False
    for s, v in now.items():
        b = base['scenarios'].get(s)
        if b is None:
            print(f'{s:10} {v["instructions"]:>14,}  new scenario, not in the baseline')
            continue
        change = v['instructions'] / b['instructions'] - 1
        if b['result'] != v['result']:
            # A different corpus or different work: the counts measure different things.
            print(f'{s:10} {v["instructions"]:>14,}  not comparable, result changed: '
                  f'{b["result"]!r} -> {v["result"]!r}. Refresh with --update.')
            failed = True
            continue
        note = ''
        verdict = 'ok'
        if change > THRESHOLD:
            verdict = 'REGRESSION'
            failed = failed or base['environment'] == env
        elif change < -THRESHOLD:
            verdict = 'improved: refresh the baseline'
        print(f'{s:10} {v["instructions"]:>14,}  {change:+.2%}  {verdict}{note}')
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
