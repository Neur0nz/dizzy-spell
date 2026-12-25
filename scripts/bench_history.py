#!/usr/bin/env python3
"""Bench numbers with a history: save a run's JSON record to a git branch, compare a run with
the last runs of the same machine, and draw the trend as a static HTML page. See
docs/perf/history.md.

    python scripts/bench_history.py save RUN.json [--machine M] [--branch B] [--remote R]
                                         [--no-push]
    python scripts/bench_history.py compare [RUN.json] [--k 10] [--rel 0.05] [--local] [--fail]
    python scripts/bench_history.py trend [--machine M] [--suite S] [--metric REGEX]
                                          [--max 60] [--out FILE] [--local]
    python scripts/bench_history.py list [--machine M] [--local]
    python scripts/bench_history.py --self-test

Records come from `perf_report.py run` (saved under .timings/perf/), `bench_gate.py --json`
and `bench_runs.py --json` (scripts/bench_record.py describes them).

- `save` commits the record as `runs/<machine>/<id>.json` on the history branch (default
  `claude/bench-history`: agents' sessions may push only branches named `claude/...`) with git
  plumbing and a private index, so no checkout or worktree changes, and pushes it unless
  `--no-push`. A push that loses a race is fetched and made again, up to 4 times. Nothing in
  the check tiers pushes; saving is always this explicit command. The branch is as public as
  the repository, so the record goes without its command line, whose arguments name folders,
  and needs a machine id somebody chose: `DIZZY_MACHINE` at the run, or `--machine` now.
- `compare` compares RUN (default: the newest record in .timings/perf/) with the last K
  records of the same machine id, suite and profile on the branch (and, with `--local`, in
  .timings/perf/). A metric moved when it is outside their range and further from their
  median than the noise: 3 x 1.4826 x their median absolute deviation, a share of the median
  (`--rel`, default 0.05, for counts and modeled times; `--rel-time`, default 0.5, for
  wall-clock times, as `perf_report.py compare`), or 0.5 (1 for wall-clock times, in ms),
  whichever is largest. Fewer than 3 earlier runs: printed,
  never flagged. Exit 0, or 1 with `--fail` when
  something moved.
- `trend` writes an HTML page (inline SVG, no scripts or downloads) with one small chart per
  metric for each machine and suite: the metrics that moved most in the latest run first.

`--repo DIR` runs git in another clone of this repository (default: this one). Runs from
different machine ids are never compared or drawn on one chart.
"""

import html
import json
import os
import re
import statistics
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bench_record  # noqa: E402

BRANCH = 'claude/bench-history'
REMOTE = 'origin'
ROOT = bench_record.ROOT
LOCAL = os.path.join(ROOT, bench_record.DIR)
ATTEMPTS = 4
README = """# Bench history

One JSON file per benchmark run, under `runs/<machine id>/`, written by
`scripts/bench_history.py save` from the main branches of this repository. Compare and draw
them with `scripts/bench_history.py compare` and `trend` (docs/perf/history.md there).
This branch holds no code and is never merged.
"""


class GitError(RuntimeError):
    pass


def git(args, repo=None, env=None, input=None, check=True):
    r = subprocess.run(['git', *args], cwd=repo or ROOT, env=env, input=input,
                       capture_output=True, text=True)
    if check and r.returncode != 0:
        raise GitError(f'git {" ".join(args)}: {r.stderr.strip() or r.stdout.strip()}')
    return r


def rev(ref, repo=None):
    r = git(['rev-parse', '--verify', '-q', ref + '^{commit}'], repo, check=False)
    return r.stdout.strip() if r.returncode == 0 else None


def fetch(remote, branch, repo=None):
    """Bring the remote's history branch to refs/remotes/<remote>/<branch>. Returns False
    when the remote has no such branch, raises GitError when the fetch itself failed."""
    r = git(['ls-remote', '--heads', remote, branch], repo, check=False)
    if r.returncode != 0:
        raise GitError(f'cannot reach {remote}: {r.stderr.strip()}')
    if not r.stdout.strip():
        return False
    git(['fetch', '-q', remote, f'+refs/heads/{branch}:refs/remotes/{remote}/{branch}'], repo)
    return True


def tree_files(ref, repo=None, prefix='runs/'):
    """{path: blob sha} under `prefix` at `ref`."""
    r = git(['ls-tree', '-r', ref, '--', prefix], repo)
    out = {}
    for line in r.stdout.splitlines():
        meta, path = line.split('\t', 1)
        out[path] = meta.split()[2]
    return out


def public(rec, machine=None):
    """`rec` as anyone may read it: without the command line, whose arguments name folders, and
    under a machine id somebody chose (`machine`, or the run's DIZZY_MACHINE). The id a run gets
    by itself is a hash of the host name, short enough to check guesses against."""
    if machine:
        name, _ = bench_record.machine_id({'DIZZY_MACHINE': machine})
        rec = dict(rec, machine=name, machine_source='--machine')
    if rec['machine_source'] == 'hostname':
        raise SystemExit(f'{rec["machine"]} is made from the host name, and the history branch is '
                         'public: name the machine with --machine, for example win11-sata')
    return {k: v for k, v in rec.items() if k != 'command'}


def commit_record(rec, branch, remote, repo=None, push=True, machine=None):
    """Commit `rec`, as `public` leaves it, to `branch` on top of the remote's and the local
    branch's runs; push it. Returns (commit sha, path in the branch)."""
    rec = public(rec, machine)
    path = f'runs/{rec["machine"]}/{rec["id"]}.json'
    body = json.dumps(rec, indent=1, sort_keys=True) + '\n'
    # Never the name and address git is set up with, which may be a person's own.
    env = dict(os.environ, GIT_AUTHOR_NAME='bench-history',
               GIT_AUTHOR_EMAIL='bench-history@localhost', GIT_COMMITTER_NAME='bench-history',
               GIT_COMMITTER_EMAIL='bench-history@localhost')
    last = None
    for attempt in range(ATTEMPTS):
        if push:
            try:
                fetch(remote, branch, repo)
            except GitError as e:
                last = e
                time.sleep(2 ** (attempt + 1))
                continue
        # Without a push, the remote's runs as last fetched, so a later push only adds.
        theirs = rev(f'refs/remotes/{remote}/{branch}', repo)
        mine = rev(f'refs/heads/{branch}', repo)
        with tempfile.TemporaryDirectory() as d:
            e = dict(env, GIT_INDEX_FILE=os.path.join(d, 'index'))
            base = theirs or mine
            if base:
                git(['read-tree', base], repo, env=e)
            else:
                git(['read-tree', '--empty'], repo, env=e)
            # The union of both sides' runs: files are only ever added, under unique names.
            parents = [p for p in (theirs, mine) if p]
            if theirs and mine and theirs != mine:
                if git(['merge-base', '--is-ancestor', mine, theirs], repo,
                       check=False).returncode == 0:
                    parents = [theirs]
                else:
                    have = tree_files(theirs, repo)
                    for p, blob in tree_files(mine, repo).items():
                        if p not in have:
                            git(['update-index', '--add', '--cacheinfo',
                                 f'100644,{blob},{p}'], repo, env=e)
                    if git(['merge-base', '--is-ancestor', theirs, mine], repo,
                           check=False).returncode == 0:
                        parents = [mine]
            blob = git(['hash-object', '-w', '--stdin'], repo, input=body).stdout.strip()
            git(['update-index', '--add', '--cacheinfo', f'100644,{blob},{path}'], repo, env=e)
            if not base:
                rb = git(['hash-object', '-w', '--stdin'], repo, input=README).stdout.strip()
                git(['update-index', '--add', '--cacheinfo', f'100644,{rb},README.md'], repo,
                    env=e)
            tree = git(['write-tree'], repo, env=e).stdout.strip()
        msg = (f'bench: {rec["machine"]} {rec["suite"]} at {rec["commit_short"]}\n\n'
               f'{rec["utc"]}, {rec["profile"]}, {rec["rustc"]}\n')
        args = ['commit-tree', tree, '-m', msg]
        for p in parents:
            args += ['-p', p]
        commit = git(args, repo, env=env).stdout.strip()
        git(['update-ref', f'refs/heads/{branch}', commit] + ([mine] if mine else ['']), repo)
        if not push:
            return commit, path
        r = git(['push', '-q', remote, f'{commit}:refs/heads/{branch}'], repo, check=False)
        if r.returncode == 0:
            git(['update-ref', f'refs/remotes/{remote}/{branch}', commit], repo)
            return commit, path
        last = GitError(r.stderr.strip())
        # Rejected (someone pushed first) or the network failed: fetch and build again.
        time.sleep(2 ** attempt if 'rejected' in r.stderr else 2 ** (attempt + 1))
    raise GitError(f'could not push to {remote} {branch} after {ATTEMPTS} attempts: {last}')


def branch_records(branch, remote, repo=None, do_fetch=True):
    """Every record on the history branch: the remote's (fetched when it can be) and the
    local branch's, which also holds runs saved with `--no-push`."""
    if do_fetch:
        try:
            fetch(remote, branch, repo)
        except GitError as e:
            print(f'note: {e}; reading the local branch', file=sys.stderr)
    files = {}
    for ref in (f'refs/remotes/{remote}/{branch}', f'refs/heads/{branch}'):
        if rev(ref, repo):
            files.update(tree_files(ref, repo))
    if not files:
        return []
    batch = ''.join(f'{blob}\n' for blob in files.values())
    out = subprocess.run(['git', 'cat-file', '--batch'], cwd=repo or ROOT, input=batch.encode(),
                         capture_output=True, check=True).stdout
    recs, i = [], 0
    for _ in files:
        nl = out.index(b'\n', i)
        size = int(out[i:nl].split()[2])
        body = out[nl + 1:nl + 1 + size]
        i = nl + 1 + size + 1
        try:
            r = json.loads(body)
        except ValueError:
            continue
        if r.get('schema') == bench_record.SCHEMA:
            recs.append(r)
    return recs


def local_records(d=LOCAL):
    out = []
    if os.path.isdir(d):
        for n in os.listdir(d):
            if n.endswith('.json'):
                try:
                    out.append(bench_record.load(os.path.join(d, n)))
                except (ValueError, OSError):
                    pass
    return out


def gather(args, repo=None):
    recs = branch_records(args.get('branch', BRANCH), args.get('remote', REMOTE), repo,
                          not args.get('no_fetch'))
    if args.get('local'):
        recs += local_records(args.get('local_dir', LOCAL))
    by_id = {}
    for r in recs:
        # The branch keeps runs/<machine>/<id>.json: an id is unique within a machine only.
        by_id.setdefault((r['machine'], r['id']), r)
    return sorted(by_id.values(), key=lambda r: r['utc'])


def same_series(a, b):
    return (a['machine'], a['suite'], a['profile']) == (b['machine'], b['suite'], b['profile'])


TIME_WORDS = {'p50', 'p90', 'p95', 'p99', 'p999', 'max', 'min', 'mean'}


def is_time(key):
    """A wall-clock metric (`... :: cold_ms`, `open_ms :: value`, `typing.pooled :: p95`),
    which moves with the machine's load; counts and modeled times do not."""
    scen, _, metric = key.rpartition(' :: ')
    if metric.startswith('model') or metric == 'instructions':
        return False
    return (metric in ('ms', 'us') or metric.endswith('_ms') or metric.endswith('_us')
            or metric in TIME_WORDS or (metric == 'value' and scen.endswith('_ms')))


def noise(vals, rel, floor=0.5):
    med = statistics.median(vals)
    mad = statistics.median(abs(v - med) for v in vals)
    return med, max(3 * 1.4826 * mad, rel * abs(med), floor)


def compare(run, history, k=10, rel=0.05, rel_time=0.5):
    """(rows, earlier runs used). A row: (metric, now, median, lo, hi, n, moved). A metric
    moved when it is outside the earlier runs' range and further from their median than
    the noise (`rel_time` instead of `rel` for wall-clock metrics)."""
    earlier = [r for r in history if same_series(r, run) and r['id'] != run['id']
               and r['utc'] <= run['utc']][-k:]
    now = bench_record.flatten(run)
    series = [bench_record.flatten(r) for r in earlier]
    rows = []
    for m, v in now.items():
        vals = [s[m] for s in series if m in s]
        if not vals:
            rows.append((m, v, None, None, None, 0, False))
            continue
        med, tol = noise(vals, *((rel_time, 1.0) if is_time(m) else (rel, 0.5)))
        moved = len(vals) >= 3 and abs(v - med) > tol and not min(vals) <= v <= max(vals)
        rows.append((m, v, med, min(vals), max(vals), len(vals), moved))
    return rows, earlier


def print_compare(run, rows, earlier, show_all=False):
    print(f'{run["machine"]} / {run["suite"]} / {run["profile"]} at {run["commit_short"]} '
          f'({run["utc"]}) against {len(earlier)} earlier run(s) of the same machine')
    if earlier:
        rustcs = {r['rustc'] for r in earlier} | {run['rustc']}
        if len(rustcs) > 1:
            print(f'note: compilers differ across these runs: {", ".join(sorted(rustcs))}')
    if len(earlier) < 3:
        print('fewer than 3 earlier runs: shown, not judged')
    moved = [r for r in rows if r[6]]
    shown = rows if show_all or len(earlier) < 3 else moved
    if shown:
        print(f'{"metric":60} {"now":>12} {"median":>12} {"earlier range":>23} {"n":>3}  change')
    for m, v, med, lo, hi, n, mv in sorted(shown, key=lambda r: r[0]):
        if med is None:
            print(f'{m[:60]:60} {v:12.6g} {"-":>12} {"(new)":>23} {0:3}')
            continue
        change = (v - med) / abs(med) if med else float('inf')
        tag = ('  UP' if v > med else '  DOWN') if mv else ''
        print(f'{m[:60]:60} {v:12.6g} {med:12.6g} {f"[{lo:.6g}..{hi:.6g}]":>23} {n:3}  '
              f'{change:+.1%}{tag}')
    print(f'({len(rows)} metrics; {len(moved)} moved beyond noise)')
    return len(moved)


# ---------- the trend page ----------

CSS = """
:root{--bg:#fbfbfa;--fg:#1d1d1b;--muted:#6b6b66;--line:#2f6fb0;--band:#2f6fb022;
--hot:#c2410c;--card:#ffffff;--rule:#e4e4df}
@media (prefers-color-scheme:dark){:root:not([data-theme="light"]){--bg:#161615;--fg:#ececea;
--muted:#9a9a94;--line:#7ab0e6;--band:#7ab0e62a;--hot:#fb923c;--card:#1f1f1d;--rule:#33332f}}
:root[data-theme="dark"]{--bg:#161615;--fg:#ececea;--muted:#9a9a94;--line:#7ab0e6;
--band:#7ab0e62a;--hot:#fb923c;--card:#1f1f1d;--rule:#33332f}
body{background:var(--bg);color:var(--fg);font:14px/1.45 system-ui,sans-serif;margin:0;
padding:16px}
h1{font-size:20px;margin:0 0 4px}h2{font-size:16px;margin:28px 0 4px}
p,.meta{color:var(--muted);margin:0 0 12px}
.grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(260px,1fr));gap:10px}
.c{background:var(--card);border:1px solid var(--rule);border-radius:6px;padding:8px 10px}
.c h3{font-size:12px;font-weight:600;margin:0;overflow-wrap:anywhere}
.c .v{font-size:12px;color:var(--muted)}.c.moved h3,.c.moved .v b{color:var(--hot)}
svg{display:block;width:100%;height:auto}
"""


def spark(vals, labels, k, rel, floor=0.5):
    w, h, pad = 240, 64, 4
    lo, hi = min(vals), max(vals)
    if hi == lo:
        hi, lo = hi + 1, lo - 1
    x = (lambda i: pad + (w - 2 * pad) * (i / max(len(vals) - 1, 1)))
    y = (lambda v: h - pad - (h - 2 * pad) * (v - lo) / (hi - lo))
    parts = [f'<svg viewBox="0 0 {w} {h}" role="img">']
    base = vals[-k - 1:-1]
    if len(base) >= 3:
        med, tol = noise(base, rel, floor)
        y1, y2 = y(min(med + tol, hi)), y(max(med - tol, lo))
        parts.append(f'<rect x="0" y="{y1:.1f}" width="{w}" height="{max(y2 - y1, 1):.1f}" '
                     f'style="fill:var(--band)"/>')
    pts = ' '.join(f'{x(i):.1f},{y(v):.1f}' for i, v in enumerate(vals))
    parts.append(f'<polyline points="{pts}" style="fill:none;stroke:var(--line);'
                 f'stroke-width:1.5"/>')
    for i, (v, lab) in enumerate(zip(vals, labels)):
        last = i == len(vals) - 1
        parts.append(f'<circle cx="{x(i):.1f}" cy="{y(v):.1f}" r="{3 if last else 2}" '
                     f'style="fill:var(--{"hot" if last else "line"})"><title>'
                     f'{html.escape(lab)}: {v:.6g}</title></circle>')
    parts.append('</svg>')
    return ''.join(parts)


def trend_html(recs, machine=None, suite=None, metric=None, most=60, k=10, rel=0.05,
               rel_time=0.5):
    series = {}
    for r in recs:
        if machine and r['machine'] != machine or suite and r['suite'] != suite:
            continue
        series.setdefault((r['machine'], r['suite'], r['profile']), []).append(r)
    pat = re.compile(metric) if metric else None
    body = ['<h1>Bench history</h1>',
            '<p>One chart per metric, oldest run on the left. The band is the noise around '
            'the median of the earlier runs (as <code>bench_history.py compare</code> judges '
            'it); the last point is the latest run. Each machine id has its own section: '
            'runs of different machines are never compared.</p>']
    for (m, s, prof), rs in sorted(series.items()):
        rs.sort(key=lambda r: r['utc'])
        flats = [bench_record.flatten(r) for r in rs]
        keys = sorted({kk for f in flats for kk in f if not pat or pat.search(kk)})
        scored = []
        for key in keys:
            pts = [(f[key], f'{r["commit_short"]} {r["utc"]}') for r, f in zip(rs, flats)
                   if key in f]
            vals = [p[0] for p in pts]
            score = 0.0
            base = vals[-k - 1:-1]
            r = rel_time if is_time(key) else rel
            if len(base) >= 3 and not min(base) <= vals[-1] <= max(base):
                med, tol = noise(base, r, 1.0 if is_time(key) else 0.5)
                score = abs(vals[-1] - med) / tol
            scored.append((score, key, vals, [p[1] for p in pts]))
        scored.sort(key=lambda t: (-t[0], t[1]))
        body.append(f'<h2>{html.escape(m)} &middot; {html.escape(s)} &middot; '
                    f'{html.escape(prof)}</h2>')
        last = rs[-1]
        body.append(f'<div class="meta">{len(rs)} runs, latest {html.escape(last["commit_short"])}'
                    f' at {html.escape(last["utc"])}, {html.escape(last["os"])}, '
                    f'{html.escape(last["rustc"])}; {min(len(scored), most)} of {len(scored)} '
                    f'metrics shown</div><div class="grid">')
        for score, key, vals, labels in scored[:most]:
            moved = score > 1
            body.append(f'<div class="c{" moved" if moved else ""}"><h3>{html.escape(key)}</h3>'
                        f'<div class="v">latest <b>{vals[-1]:.6g}</b>'
                        f'{" (moved)" if moved else ""} &middot; range {min(vals):.4g} to '
                        f'{max(vals):.4g}</div>'
                        f'{spark(vals, labels, k, *((rel_time, 1.0) if is_time(key) else (rel, 0.5)))}</div>')
        body.append('</div>')
    if not series:
        body.append('<p>No runs match.</p>')
    return ('<!doctype html><html lang="en"><head><meta charset="utf-8">'
            '<meta name="viewport" content="width=device-width,initial-scale=1">'
            f'<title>Bench history</title><style>{CSS}</style></head><body>'
            + '\n'.join(body) + '</body></html>\n')


# ---------- the command line ----------

def parse(argv):
    flags = {'--no-push': 'no_push', '--local': 'local', '--fail': 'fail',
             '--no-fetch': 'no_fetch', '--all': 'all'}
    values = {'--branch': 'branch', '--remote': 'remote', '--k': 'k', '--rel': 'rel',
              '--rel-time': 'rel_time',
              '--machine': 'machine', '--suite': 'suite', '--metric': 'metric',
              '--max': 'max', '--out': 'out', '--repo': 'repo'}
    args, pos, i = {}, [], 0
    while i < len(argv):
        a = argv[i]
        if a in flags:
            args[flags[a]] = True
            i += 1
        elif a in values and i + 1 < len(argv):
            args[values[a]] = argv[i + 1]
            i += 2
        elif a.startswith('--'):
            raise SystemExit(f'unknown option {a}\n{__doc__}')
        else:
            pos.append(a)
            i += 1
    return pos, args


def newest_local():
    recs = local_records()
    if not recs:
        raise SystemExit(f'no record in {LOCAL}; give one: bench_history.py compare RUN.json')
    return max(recs, key=lambda r: r['utc'])


def main(argv):
    if argv == ['--self-test']:
        self_test()
        return 0
    if not argv or argv[0] not in ('save', 'compare', 'trend', 'list'):
        print(__doc__)
        return 2
    cmd = argv[0]
    pos, a = parse(argv[1:])
    branch, remote = a.get('branch', BRANCH), a.get('remote', REMOTE)
    repo = a.get('repo')
    if cmd == 'save':
        if len(pos) != 1:
            print(__doc__)
            return 2
        rec = bench_record.load(pos[0])
        commit, path = commit_record(rec, branch, remote, repo, push=not a.get('no_push'),
                                     machine=a.get('machine'))
        where = 'local branch only' if a.get('no_push') else f'pushed to {remote}'
        print(f'saved {path} on {branch} ({commit[:10]}, {where})')
        return 0
    k, rel = int(a.get('k', 10)), float(a.get('rel', 0.05))
    rel_time = float(a.get('rel_time', 0.5))
    if cmd == 'compare':
        run = bench_record.load(pos[0]) if pos else newest_local()
        rows, earlier = compare(run, gather(a, repo), k, rel, rel_time)
        moved = print_compare(run, rows, earlier, a.get('all'))
        return 1 if moved and a.get('fail') else 0
    recs = gather(a, repo)
    if cmd == 'list':
        for r in recs:
            if a.get('machine') and r['machine'] != a['machine']:
                continue
            print(f'{r["utc"]}  {r["machine"]:24} {r["commit_short"]}  {r["profile"]:8} '
                  f'{r["suite"]}')
        return 0
    out = a.get('out', os.path.join(LOCAL, 'trend.html'))
    page = trend_html(recs, a.get('machine'), a.get('suite'), a.get('metric'),
                      int(a.get('max', 60)), k, rel, rel_time)
    os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
    with open(out, 'w', encoding='utf-8') as f:
        f.write(page)
    print(f'wrote {out} ({len(recs)} runs, {len(page) // 1024} KiB)')
    return 0


def self_test():
    bench_record.self_test()
    with tempfile.TemporaryDirectory() as d:
        bare, a, b = (os.path.join(d, n) for n in ('remote.git', 'a', 'b'))
        git(['init', '-q', '--bare', bare], d)
        for clone in (a, b):
            git(['init', '-q', clone], d)
            git(['remote', 'add', 'origin', bare], clone)
            git(['config', 'user.email', 't@example.invalid'], clone)
            git(['config', 'user.name', 't'], clone)

        def rec(i, machine='cloud-4c', ms=10.0, suite='perf core 1000'):
            r = {'schema': 1, 'id': f'2026120{i}T000000Z-abc{i}-x-{machine}', 'kind': 'perf-core',
                 'suite': suite, 'commit': f'abc{i}', 'commit_short': f'abc{i}', 'dirty': False,
                 'branch': 'x', 'utc': f'2026-12-0{i}T00:00:00Z', 'machine': machine,
                 'machine_source': 'DIZZY_MACHINE', 'os': 'Linux', 'cpus': 4, 'cpu': 'x',
                 'rustc': 'rustc 1.100.1', 'profile': 'release', 'runs': 1,
                 'command': ['/home/ada/target/release/examples/perf', 'core', '/home/ada/taxes'],
                 'scenarios': {'base.build': {'ms': ms}, 'pages q': {'pages': 47}}}
            return r

        # Two clones save in turn; the second is behind and must fetch and stack, not force.
        commit_record(rec(1, ms=10.0), BRANCH, 'origin', a)
        commit_record(rec(2, ms=11.0), BRANCH, 'origin', b)
        commit_record(rec(3, ms=9.5), BRANCH, 'origin', a)
        # A save that never reached the remote, then one that does: both runs survive.
        commit_record(rec(4, ms=10.5), BRANCH, 'origin', b, push=False)
        assert '20261204T000000Z-abc4-x-cloud-4c' in {
            r['id'] for r in branch_records(BRANCH, 'origin', b)}, 'a --no-push run is read'
        commit_record(rec(5, ms=10.2, machine='win11-sata'), BRANCH, 'origin', a)
        commit_record(rec(6, ms=10.1), BRANCH, 'origin', b)
        got = branch_records(BRANCH, 'origin', a)
        assert len(got) == 6, [r['id'] for r in got]
        log = git(['log', '--format=%s', f'refs/remotes/origin/{BRANCH}'], a).stdout
        assert log.count('bench:') == 6, log
        files = tree_files(f'refs/remotes/origin/{BRANCH}', a)
        assert 'runs/win11-sata/20261205T000000Z-abc5-x-win11-sata.json' in files
        assert git(['show', f'refs/remotes/origin/{BRANCH}:README.md'], a).stdout == README
        # What is pushed names no folder, no host and no person.
        by_host = dict(rec(8), machine='win-8c-f1d2e3', machine_source='hostname')
        try:
            commit_record(by_host, BRANCH, 'origin', a)
            raise AssertionError('a machine id made from the host name must be refused')
        except SystemExit:
            pass
        _, path = commit_record(by_host, 'named', 'origin', a, machine='win11-hdd')
        assert path == 'runs/win11-hdd/20261208T000000Z-abc8-x-cloud-4c.json', path
        for branch in (BRANCH, 'named'):
            log = git(['log', '-p', '--format=fuller', f'refs/remotes/origin/{branch}'], a).stdout
            assert 'bench-history@localhost' in log, log
            for private in ('/home/ada', 'win-8c', 't@example.invalid'):
                assert private not in log, (branch, private)
        recs = sorted(got, key=lambda r: r['utc'])
        # Only the same machine's runs are compared; 4 earlier cloud runs here.
        slow = rec(7, ms=20.0)
        slow['scenarios']['pages q']['pages'] = 47
        rows, earlier = compare(slow, recs)
        assert len(earlier) == 5 and all(r['machine'] == 'cloud-4c' for r in earlier), \
            [r['id'] for r in earlier]
        byname = {r[0]: r for r in rows}
        assert byname['base.build :: ms'][6] and not byname['pages q :: pages'][6], rows
        assert is_time('base.build :: ms') and is_time('open_ms :: value')
        assert is_time('typing.pooled :: p95') and not is_time('name e :: model_cold_ms')
        assert not is_time('name e :: pages') and not is_time('mem.peak :: mb')
        assert is_time('name e :: cold_ms') and not is_time('x :: items')
        assert not is_time('typing.paint :: ms_over') and not is_time('x :: status')
        same = rec(7, ms=10.3)
        rows, _ = compare(same, recs)
        assert not any(r[6] for r in rows), rows
        win = rec(7, ms=10.3, machine='win11-sata')
        rows, earlier = compare(win, recs)
        assert len(earlier) == 1 and not any(r[6] for r in rows), (earlier, rows)
        page = trend_html(recs + [slow])
        assert page.count('<svg') == 4 and 'win11-sata' in page and 'moved' in page, page
        assert '<script' not in page
    # The record writers parse what they ran the same way.
    import bench_gate  # noqa: F401 - it must import: check.py's gate runs it
    import perf_report
    r = perf_report.record(['build.time\t582.228\tms', 'mem.run_peak\t200.9\tMB'], 1000,
                           ['perf', 'core', 'x', '1000'], 7662.8, 115_800_000)
    assert r['suite'] == 'perf core 1000' and r['profile'] == 'release', r
    assert r['scenarios'] == {'build.time': {'ms': 582.228}, 'mem.run_peak': {'mb': 200.9},
                              'process': {'wall_ms': 7662.8, 'peak_mb': 115.8}}, r['scenarios']
    print('bench_history self-test: ok')


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
