"""One benchmark run as one JSON record, tagged with the machine it ran on. See
docs/perf/history.md.

Used by scripts/perf_report.py, scripts/bench_gate.py, scripts/bench_runs.py and
scripts/bench_history.py; not a command of its own. A record:

    {"schema": 1, "id": "20261205T101500Z-6a8b80d-perf-core-1000000",
     "kind": "perf-core", "suite": "perf core 1000000",
     "commit": "<full sha>", "commit_short": "6a8b80d", "dirty": false, "branch": "...",
     "utc": "2026-12-05T10:15:00Z",
     "machine": "cloud-4c", "machine_source": "DIZZY_MACHINE",
     "os": "Linux-6.18...-x86_64", "cpus": 4, "cpu": "...", "rustc": "rustc 1.100.1 (...)",
     "profile": "release",
     "command": ["target/release/examples/perf", "core", ...],     # never pushed: it names folders
     "runs": 1,
     "scenarios": {"<scenario>": {"<metric>": <number>, ...}, ...},
     "ranges": {"<scenario>": {"<metric>": [min, max]}}        # only over several runs
    }

Scenario and metric names are the benchmark's own (docs/perf/history.md lists how its text
is read), so `paged_bench` gives `name config` -> `cold_ms`, `pages`, `wasted`, ... and the
instruction gate `name` -> `instructions`. The runner adds a `process` scenario: `wall_ms` of
the whole process and `peak_mb`, its peak resident memory (Linux `ru_maxrss`, Windows peak
working set), where the operating system says.

The machine id is `DIZZY_MACHINE` when set (`cloud-4c`, `win11-sata`), otherwise
`<os>-<cpus>c-<hash of the host name>`. Runs are compared only with runs of the same machine
id: a virtual machine and a desktop PC differ by more than any change measured on one of them.
"""

import datetime
import hashlib
import json
import os
import platform
import re
import statistics
import subprocess
import sys
import time

SCHEMA = 1
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DIR = os.path.join('.timings', 'perf')

# A field that is a number, alone.
NUM = re.compile(r'^[-+]?(\d+\.?\d*|\.\d+)([eE][-+]?\d+)?$')
# A header line's fields: names, no numbers, no spaces.
NAME = re.compile(r'^[A-Za-z_][\w.]*$')
# Units a `name<TAB>value<TAB>unit` line may end with; the metric is named by the unit.
UNITS = {'ms': 'ms', 'us': 'us', 's': 's', 'mb': 'mb', 'mib': 'mib', 'gb': 'gb', 'kb': 'kb',
         'b': 'bytes', 'bytes': 'bytes', '%': 'pct', 'pages': 'pages', 'ns': 'ns'}
# Header columns that name a row rather than measure it, even when their values are numbers
# (tiny_bench's `len`, the keystroke count of the word typed so far).
ID_COLUMNS = {'len', 'word', 'query', 'class', 'what', 'label', 'scenario'}
WORD = re.compile(r'[A-Za-z_][\w.]*|[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?|[,{}()\[\];]')


def _run(cmd, cwd=None):
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, cwd=cwd or ROOT)
    except OSError:
        return None
    return r.stdout.strip() if r.returncode == 0 else None


def utc_now():
    return datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')


def os_name():
    s = platform.system().lower()
    return {'windows': 'win', 'darwin': 'mac'}.get(s, s)


def machine_id(environ=None, hostname=None):
    """(id, where it came from)."""
    environ = os.environ if environ is None else environ
    m = environ.get('DIZZY_MACHINE', '').strip()
    if m:
        if not re.match(r'^[A-Za-z0-9][\w.-]*$', m):
            raise ValueError(f'DIZZY_MACHINE={m!r}: use letters, digits, dot, dash, underscore')
        return m, 'DIZZY_MACHINE'
    host = hostname if hostname is not None else platform.node()
    h = hashlib.sha1(host.encode()).hexdigest()[:6]
    return f'{os_name()}-{os.cpu_count() or 0}c-{h}', 'hostname'


def cpu_model():
    try:
        with open('/proc/cpuinfo') as f:
            for line in f:
                if line.startswith('model name'):
                    return line.split(':', 1)[1].strip()
    except OSError:
        pass
    return platform.processor() or platform.machine()


def git_info(cwd=None):
    full = _run(['git', 'rev-parse', 'HEAD'], cwd) or ''
    status = _run(['git', 'status', '--porcelain', '--untracked-files=no'], cwd)
    return {
        'commit': full,
        'commit_short': full[:7] or 'nosha',
        'dirty': bool(status),
        'branch': _run(['git', 'rev-parse', '--abbrev-ref', 'HEAD'], cwd) or '',
    }


def profile_of(cmd):
    """The cargo profile a benchmark binary was built with, from its path."""
    parts = re.split(r'[\\/]', cmd[0]) if cmd else []
    for p in ('gate', 'release', 'debug', 'bench'):
        if p in parts:
            return p
    return 'unknown'


def suite_of(cmd):
    """A name for what was run: the program and its arguments that are not paths."""
    if not cmd:
        return 'unknown'
    prog = re.split(r'[\\/]', cmd[0])[-1]
    prog = re.sub(r'\.exe$', '', prog)
    args = [a for a in cmd[1:] if '/' not in a and '\\' not in a and not os.path.exists(a)]
    return ' '.join([prog] + args)


def slug(s):
    return re.sub(r'[^A-Za-z0-9.]+', '-', s).strip('-')[:60] or 'run'


# ---------- reading a benchmark's text ----------

def _number(s):
    return float(s) if NUM.match(s) else None


def _pairs(field):
    """`word number` pairs inside one field: `p50 2.71`, `hits: 10, misses: 2`,
    `max in flight 3`, `0.5 MB`. Words before a number name it, or else a unit after it;
    punctuation starts a new name."""
    out, words, bare = [], [], None
    for t in WORD.findall(field):
        v = _number(t)
        if v is not None:
            if words:
                out.append(('_'.join(words), v))
                bare = None
            else:
                bare = v  # `0.5 MB`: named by the unit after it, if one follows
            words = []
        elif t in ',{}()[];':
            words, bare = [], None
        elif bare is not None and t.lower() in UNITS:
            out.append((UNITS[t.lower()], bare))
            bare = None
        else:
            words.append(t)
            bare = None
    return out


def _put(scenarios, scen, metric, value):
    d = scenarios.setdefault(scen, {})
    name, k = metric, 2
    while name in d:
        name, k = f'{metric}_{k}', k + 1
    d[name] = value


def parse_text(lines):
    """The scenarios and numbers of a benchmark's text output.

    - A header line (three or more tab-separated names, no numbers) names the columns of the
      lines after it that have as many fields and a number in every column but the first
      and the `ID_COLUMNS`: the row's scenario is its non-number fields
      and its `ID_COLUMNS` (`name config`), its metrics the other columns (`cold_ms`,
      `pages`). A header whose first field is `<x>.<suffix>` (paged_bench's `class.reads`)
      matches rows `<class>.<suffix>`, whose metrics join the `<class>` row's scenario.
    - `name<TAB>value[<TAB>unit]`: scenario `name`, metric named by the unit (`ms`, `mb`) or
      `value`.
    - Any other field: its `word number` pairs (`p50 2.71`, `hits: 10`).
    A scenario seen twice gets `#2`, `#3` on its later lines."""
    scenarios = {}
    headers = {}  # field count -> header fields
    seen = {}
    for raw in lines:
        line = raw.rstrip('\r\n')
        if not line.strip():
            continue
        f = line.split('\t')
        if len(f) >= 3 and all(NAME.match(x) for x in f):
            headers[len(f)] = f
            continue
        h = headers.get(len(f))
        # A row: numbers in every column but the first and the naming ones.
        if h is not None and any(_number(x) is not None for x in f) and all(
                i == 0 or name in ID_COLUMNS or _number(val) is not None
                for i, (name, val) in enumerate(zip(h, f))):
            ids, metrics = [], []
            for name, val in zip(h, f):
                v = _number(val)
                if v is None or name in ID_COLUMNS:
                    ids.append(val)
                else:
                    metrics.append((name, v))
            if '.' in h[0] and ids and ids[0].endswith('.' + h[0].split('.', 1)[1]):
                ids[0] = ids[0][:-(len(h[0].split('.', 1)[1]) + 1)]
                scen = ' '.join(ids)  # joins the row it reads for, seen or not
            else:
                scen = ' '.join(ids)
                n = seen.get(scen, 0) + 1
                seen[scen] = n
                if n > 1:
                    scen = f'{scen}#{n}'
            for name, v in metrics:
                scenarios.setdefault(scen, {})[name] = v
            continue
        scen = f[0].strip()
        if not scen:
            continue
        rest = f[1:]
        got = []
        if rest and _number(rest[0].strip()) is not None:
            v = _number(rest[0].strip())
            unit = rest[1].strip().lower() if len(rest) > 1 else ''
            unit = unit.split()[0] if unit else ''
            got.append((UNITS.get(unit, 'value'), v))
            rest = rest[1:]
        for x in rest:
            got.extend(_pairs(x))
        if not got:
            continue
        n = seen.get(scen, 0) + 1
        seen[scen] = n
        if n > 1:
            scen = f'{scen}#{n}'
        for name, v in got:
            _put(scenarios, scen, name, v)
    return scenarios


# ---------- running and recording ----------

def run_measured(cmd, stdout_path=None):
    """Run `cmd`, its stdout captured (and written to `stdout_path`). Returns
    (exit code, stdout text, wall ms, peak resident bytes or None)."""
    start = time.monotonic()
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE)
    out = p.stdout.read()
    p.stdout.close()
    peak = None
    if hasattr(os, 'wait4'):
        _, status, ru = os.wait4(p.pid, 0)
        p.returncode = os.waitstatus_to_exitcode(status)
        # ru_maxrss: KiB on Linux, bytes on macOS.
        peak = ru.ru_maxrss * (1 if sys.platform == 'darwin' else 1024)
    else:
        p.wait()
        peak = _windows_peak(p)
    wall = (time.monotonic() - start) * 1e3
    text = out.decode('utf-8', errors='replace')
    if stdout_path:
        with open(stdout_path, 'w', encoding='utf-8') as f:
            f.write(text)
    return p.returncode, text, wall, peak


def _windows_peak(p):
    """The peak working set of an exited child, from its still-open process handle."""
    try:
        import ctypes
        from ctypes import wintypes

        class PMC(ctypes.Structure):
            _fields_ = [('cb', wintypes.DWORD), ('PageFaultCount', wintypes.DWORD),
                        ('PeakWorkingSetSize', ctypes.c_size_t),
                        ('WorkingSetSize', ctypes.c_size_t),
                        ('QuotaPeakPagedPoolUsage', ctypes.c_size_t),
                        ('QuotaPagedPoolUsage', ctypes.c_size_t),
                        ('QuotaPeakNonPagedPoolUsage', ctypes.c_size_t),
                        ('QuotaNonPagedPoolUsage', ctypes.c_size_t),
                        ('PagefileUsage', ctypes.c_size_t),
                        ('PeakPagefileUsage', ctypes.c_size_t)]
        c = PMC()
        c.cb = ctypes.sizeof(PMC)
        ok = ctypes.windll.psapi.GetProcessMemoryInfo(wintypes.HANDLE(int(p._handle)),
                                                     ctypes.byref(c), c.cb)
        return c.PeakWorkingSetSize if ok else None
    except Exception:  # noqa: BLE001 - best effort: no number rather than no run
        return None


def make_record(kind, suite, scenarios, profile, command=None, runs=1, ranges=None,
                cwd=None, environ=None, utc=None):
    machine, source = machine_id(environ)
    g = git_info(cwd)
    utc = utc or utc_now()
    stamp = utc.replace('-', '').replace(':', '')
    rec = {
        'schema': SCHEMA,
        'id': f'{stamp}-{g["commit_short"]}-{slug(suite)}',
        'kind': kind,
        'suite': suite,
        **g,
        'utc': utc,
        'machine': machine,
        'machine_source': source,
        'os': platform.platform(),
        'cpus': os.cpu_count() or 0,
        'cpu': cpu_model(),
        'rustc': _run(['rustc', '--version'], cwd) or '',
        'profile': profile,
        'command': list(command or []),
        'runs': runs,
        'scenarios': scenarios,
    }
    if ranges:
        rec['ranges'] = ranges
    return rec


def add_process(scenarios, wall_ms, peak_bytes):
    p = {'wall_ms': round(wall_ms, 1)}
    if peak_bytes:
        p['peak_mb'] = round(peak_bytes / 1e6, 1)
    scenarios['process'] = p
    return scenarios


def save(rec, path=None):
    """Write the record; by default to .timings/perf/<id>.json under the repository."""
    if path is None:
        path = os.path.join(ROOT, DIR, rec['id'] + '.json')
    d = os.path.dirname(os.path.abspath(path))
    os.makedirs(d, exist_ok=True)
    with open(path, 'w', encoding='utf-8') as f:
        json.dump(rec, f, indent=1, sort_keys=True)
        f.write('\n')
    return path


def load(path):
    with open(path, encoding='utf-8') as f:
        rec = json.load(f)
    if rec.get('schema') != SCHEMA:
        raise ValueError(f'{path}: schema {rec.get("schema")!r}, this script reads {SCHEMA}')
    return rec


def flatten(rec):
    """{"<scenario> :: <metric>": value} over a record's scenarios."""
    return {f'{s} :: {m}': v for s, ms in rec.get('scenarios', {}).items()
            for m, v in ms.items() if isinstance(v, (int, float))}


def median_records(per_run):
    """Scenarios of several runs -> (medians, ranges), over the runs that have each metric."""
    keys = {}
    for sc in per_run:
        for s, ms in sc.items():
            for m, v in ms.items():
                keys.setdefault((s, m), []).append(v)
    med, rng = {}, {}
    for (s, m), vals in keys.items():
        med.setdefault(s, {})[m] = statistics.median(vals)
        if len(per_run) > 1:
            rng.setdefault(s, {})[m] = [min(vals), max(vals)]
    return med, rng


def self_test():
    text = [
        'open_ms\t5082.9',
        'warm_ms\t12.0\t(index 1.5 MB at open, 3.2 MB warm)',
        'typing\tword\tper keystroke ms (first screen)',
        'typing.paint\tp50 2.71\tp95 8.46\tmax 9.10\tms over 102 keystrokes',
        'class\tquery\tcold_ms\tpages\tcount_ms\twasted',
        'name\tconfig\t5.11\t47\t9.0\t0',
        'class.reads\tquery\treads\tread_pages\tmodel_cold_ms',
        'name.reads\tconfig\t12\t47\t2.50',
        'name\tconfig\t6.00\t48\t9.5\t1',
        'base.build\t780.123\tms',
        'mem.peak\t94.2\tMB',
        'pager\tPagerStats { hits: 10, misses: 2, max_in_flight: 3 }',
        'pager.reads\t120\t0.5 MB\tmax in flight 4\twasted 7',
        'word\tlen\twhat\tcold_ms\tpages',
        'config\t3\tname\t1.25\t9',
        'config\t4\tname\t1.50\t10',
        'names\tcompressed',
    ]
    s = parse_text(text)
    assert s['open_ms'] == {'value': 5082.9}, s['open_ms']
    assert s['warm_ms']['value'] == 12.0 and s['warm_ms']['index'] == 1.5, s['warm_ms']
    assert s['typing.paint'] == {'p50': 2.71, 'p95': 8.46, 'max': 9.10, 'ms_over': 102}, \
        s['typing.paint']
    assert s['name config'] == {'cold_ms': 5.11, 'pages': 47, 'count_ms': 9.0, 'wasted': 0,
                                'reads': 12, 'read_pages': 47, 'model_cold_ms': 2.5}, \
        s['name config']
    assert s['name config#2']['pages'] == 48, s
    assert s['base.build'] == {'ms': 780.123}
    assert s['mem.peak'] == {'mb': 94.2}
    assert s['pager'] == {'hits': 10, 'misses': 2, 'max_in_flight': 3}, s['pager']
    assert s['pager.reads'] == {'value': 120, 'mb': 0.5, 'max_in_flight': 4,
                                'wasted': 7}, s['pager.reads']
    assert s['config 3 name'] == {'cold_ms': 1.25, 'pages': 9}, s
    assert s['config 4 name']['pages'] == 10
    assert 'names' not in s and 'typing' not in s
    assert machine_id({'DIZZY_MACHINE': 'cloud-4c'}) == ('cloud-4c', 'DIZZY_MACHINE')
    a, src = machine_id({}, 'host-a')
    b, _ = machine_id({}, 'host-b')
    assert src == 'hostname' and a != b and a == machine_id({}, 'host-a')[0], (a, b)
    try:
        machine_id({'DIZZY_MACHINE': 'a/b'})
        raise AssertionError('a slash in a machine id must be refused')
    except ValueError:
        pass
    assert profile_of(['target/gate/examples/paged_bench']) == 'gate'
    assert profile_of(['C:\\x\\target\\release\\examples\\perf.exe']) == 'release'
    assert suite_of(['target/gate/examples/paged_bench', '/no/such/store', 'disk', '450']) == \
        'paged_bench disk 450'
    med, rng = median_records([{'q': {'ms': 1}}, {'q': {'ms': 3}}, {'q': {'ms': 2, 'n': 5}}])
    assert med == {'q': {'ms': 2, 'n': 5}} and rng['q']['ms'] == [1, 3], (med, rng)
    code, out, wall, peak = run_measured([sys.executable, '-c', 'print("x\\t1\\tms")'])
    assert code == 0 and out.strip() == 'x\t1\tms' and wall > 0, (code, out, wall)
    assert peak is None or peak > 1_000_000, peak
    print('bench_record self-test: ok')


if __name__ == '__main__':
    if sys.argv[1:] == ['--self-test']:
        self_test()
        sys.exit(0)
    print(__doc__)
    sys.exit(2)
