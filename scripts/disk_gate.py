"""The disk gate: the pager's counters and the simulated device's time for fixed queries,
compared with a committed baseline.

Usage, from the repository root:
    python scripts/disk_gate.py            # compare; exit 1 on a regression
    python scripts/disk_gate.py --update   # rewrite bench/disk_baseline.json from this run

`examples/disk_gate.rs` (index-core) builds a fixed 500,000-entry index, saves it with its
rows on disk and a Tiny file beside it, opens both at the least page cache, and runs fixed
queries cold under the `sata-ssd` and `hdd` device models in virtual time (no sleeping;
docs/perf/device-model.md). For each query and model it prints the pages read, the pages read
ahead and evicted unread (`wasted`), the positioned reads issued and the modeled time. These
do not move with machine load, so they catch the kind of regression wall-clock numbers on a
shared machine miss: for example read-ahead reading 2-4x the pages in a small cache.

In virtual time the pager runs read-ahead on the reading thread, so which pages are read does
not hang on scheduling; but a query whose parallel lanes read on demand (Tiny's) reaches the
model in varying order, so its modeled time moves from run to run. Each metric has a relative and an absolute slack;
moving past both is a regression (or an improvement, reported so the baseline can be
refreshed and keep its ratchet). A query whose result (rows and total) changed is not
comparable: a different corpus or different work.
"""

import json
import os
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from target import target_env  # noqa: E402

BASELINE = 'bench/disk_baseline.json'
EXE = 'disk_gate' + ('.exe' if os.name == 'nt' else '')
# (relative, absolute) slack per metric. Over repeated runs on 2026-12-05 the counts did not
# move at all, nor did the store's modeled times; Tiny's modeled times moved by up to 6% on
# the SSD model and 25% on the hard drive model (its lanes read on demand from more than one
# thread, in varying order, and each change of order is a seek).
SLACK = {
    'pages': (0.02, 2),
    'wasted': (0.02, 4),
    'reads': (0.02, 2),
    'model_ms': (0.30, 2.0),
}
# Tiny's modeled times move further on a machine whose threads overlap differently: on an
# 8-core Windows PC (2026-12-06), with every count equal to the baseline's, the hard drive's
# `tiny config size:>100mb name` took 1150 -> 1595 ms (+39%) in two runs of three and the
# SSD's tiny lines 31% less. Their counts keep the tight slack above.
TINY_MODEL_SLACK = (0.50, 2.0)
METRICS = list(SLACK)


def run():
    env, target = target_env()
    subprocess.run(['cargo', 'build', '-q', '--profile', 'gate', '-p', 'index-core',
                    '--example', 'disk_gate'], check=True, env=env)
    out = subprocess.run([os.path.join(target, 'gate', 'examples', EXE)], check=True,
                         capture_output=True, text=True, env=env).stdout
    rows, corpus = {}, None
    for line in out.splitlines():
        f = line.split('\t')
        if f[0] == 'model':
            continue
        if f[0] == 'corpus':
            corpus = f'corpus {f[1]} entries {f[2]}'
            print(line)
            continue
        rows[f'{f[0]} | {f[1]}'] = {
            'pages': int(f[2]), 'wasted': int(f[3]), 'reads': int(f[4]),
            'model_ms': float(f[5]), 'result': f[6],
        }
    return corpus, rows


def verdict(metric, now, base, tiny=False):
    rel, ab = TINY_MODEL_SLACK if tiny and metric == 'model_ms' else SLACK[metric]
    over = now - base
    if over > ab and over > rel * base:
        return 'REGRESSION'
    if -over > ab and -over > rel * base:
        return 'improved'
    return None


def main():
    update = '--update' in sys.argv
    corpus, now = run()
    if update or not os.path.exists(BASELINE):
        os.makedirs(os.path.dirname(BASELINE), exist_ok=True)
        with open(BASELINE, 'w') as f:
            json.dump({'corpus': corpus, 'queries': now}, f, indent=2, sort_keys=True)
            f.write('\n')
        print(f'{len(now)} queries, baseline written to {BASELINE}')
        return 0
    with open(BASELINE) as f:
        base = json.load(f)
    if base.get('corpus') != corpus:
        print(f'baseline from {base.get("corpus")}, this run {corpus}: not comparable. '
              'Refresh with --update.')
        return 1
    failed = False
    improved = 0
    width = max(len(k) for k in now)
    for k, v in now.items():
        b = base['queries'].get(k)
        if b is None:
            print(f'{k:{width}}  new query, not in the baseline')
            continue
        if b['result'] != v['result']:
            print(f'{k:{width}}  not comparable, result changed: {b["result"]!r} -> '
                  f'{v["result"]!r}. Refresh with --update.')
            failed = True
            continue
        notes = []
        for m in METRICS:
            w = verdict(m, v[m], b[m], tiny=' | tiny ' in k)
            if w:
                notes.append(f'{m} {b[m]} -> {v[m]} {w}')
                failed |= w == 'REGRESSION'
                improved += w == 'improved'
        cells = '  '.join(f'{m} {v[m]:>8}' for m in METRICS)
        print(f'{k:{width}}  {cells}  {"; ".join(notes) or "ok"}')
    for k in base['queries']:
        if k not in now:
            print(f'{k:{width}}  in the baseline, not run')
    totals = {m: (sum(v[m] for v in now.values()),
                  sum(base['queries'][k][m] for k in now if k in base['queries']))
              for m in METRICS}
    print('total  ' + '  '.join(f'{m} {a:.1f} (baseline {b:.1f})' for m, (a, b) in totals.items()))
    if improved:
        print(f'{improved} metric(s) improved past their slack: refresh the baseline with --update')
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
