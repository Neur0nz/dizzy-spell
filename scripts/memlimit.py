#!/usr/bin/env python3
"""Run a command under an operating-system memory limit: a test oracle, never a product
mechanism.

    scripts/memlimit.py --limit 2G [--log FILE] -- command [args...]
    scripts/memlimit.py --limit 700M --stat [--swap] [--high] -- command [args...]
    scripts/memlimit.py --limit 300M --working-set -- command     # Windows: soft faults only

For a paging test rather than an oracle (docs/perf/memory.md, "A memory cap for paging
tests"): `--stat` prints what the cgroup saw at the end (peak, anon and file pages, refaults,
major faults), so a run under a cap shows how much it read back. `--swap` leaves swap allowed,
so anonymous pages page out instead of the command being killed (needs swap on the machine).
`--high` (cgroup v2) sets `memory.high` instead of `memory.max`: above it the kernel reclaims
and throttles the command but never kills it; cgroup v1 has no such file, and the run stops
with a message. Under any cap the kernel first drops the command's file pages (the page cache
of what it read, its mapped files), which makes later reads of them real disk reads; without
swap that is all it can take back before the hard limit kills.
`--working-set` (Windows) caps the working set with a job object
(`JOB_OBJECT_LIMIT_WORKINGSET`) instead of commit: pages over the cap move to the standby
list and fault back in soft, from memory, not from the pagefile. It shows the cost of a trimmed
working set, not of a disk read; real pagefile reads need memory pressure on the whole machine.

Linux: the command runs in a new memory cgroup under this process's own, with `memory.max`
(cgroup v2) or `memory.limit_in_bytes` (v1) set and no swap, so going over the limit gets it
killed by the kernel. Where no cgroup can be made, `systemd-run --user --scope` is tried.
Windows: the command runs in a job object with a per-process commit limit
(`JOB_OBJECT_LIMIT_PROCESS_MEMORY`), so an allocation past the limit fails and a Rust
program aborts. The limit is per process on Windows and for the command's whole process
tree on Linux; the commands this wraps are single test or benchmark processes.

Exit code: the command's. When the limit was hit, a line says so on stderr and the exit code
is the command's failure (137 on Linux). With no way to set a limit here (no cgroup that can
be written, macOS), the command runs without one and a line says that, so a skipped oracle is
never mistaken for a passed one.

Each run appends `utc_iso, label, limit_bytes, peak_bytes, exit_code, limited` to the log
(default .timings/memlimit.tsv), so a limit can be set from measured peaks.
"""
import datetime
import os
import shutil
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def parse_size(s):
    s = s.strip().upper()
    mult = {'K': 1 << 10, 'M': 1 << 20, 'G': 1 << 30}
    if s and s[-1] in mult:
        return int(float(s[:-1]) * mult[s[-1]])
    return int(s)


def mb(n):
    return f'{n / (1 << 20):.0f} MiB'


# ---------- Linux ----------

def cgroup_dirs():
    """(version, directory of this process's memory cgroup) for each hierarchy that has one."""
    mounts = {}
    with open('/proc/self/mountinfo') as f:
        for line in f:
            left, _, right = line.partition(' - ')
            fields, rfields = left.split(), right.split()
            if not rfields:
                continue
            fstype, opts = rfields[0], rfields[-1].split(',')
            if fstype == 'cgroup2':
                mounts.setdefault(2, fields[4])
            elif fstype == 'cgroup' and 'memory' in opts:
                mounts.setdefault(1, fields[4])
    found = []
    with open('/proc/self/cgroup') as f:
        for line in f:
            num, ctrls, path = line.rstrip('\n').split(':', 2)
            if num == '0' and ctrls == '' and 2 in mounts:
                d = mounts[2] + path
                try:
                    with open(os.path.join(d, 'cgroup.controllers')) as c:
                        if 'memory' in c.read().split():
                            found.append((2, d))
                except OSError:
                    pass
            elif 'memory' in ctrls.split(',') and 1 in mounts:
                found.append((1, mounts[1] + path))
    return found


def write(path, value):
    with open(path, 'w') as f:
        f.write(str(value))


def read_int(path, key=None):
    try:
        with open(path) as f:
            text = f.read()
    except OSError:
        return None
    if key is None:
        return int(text.strip())
    for line in text.splitlines():
        k, _, v = line.partition(' ')
        if k == key:
            return int(v)
    return None


def make_cgroup(limit, swap=False, high=False):
    """A new child cgroup with the limit set: (version, dir), or None where none can be made.
    `swap` leaves swap allowed; `high` sets cgroup v2's `memory.high` instead of `memory.max`
    (no v1 cgroup is made then: v1 has no such limit)."""
    name = f'dizzy-memlimit-{os.getpid()}'
    for version, parent in cgroup_dirs():
        if high and version != 2:
            continue
        d = os.path.join(parent, name)
        try:
            os.mkdir(d)
        except OSError:
            continue
        try:
            if version == 2:
                write(os.path.join(d, 'memory.high' if high else 'memory.max'), limit)
                if not swap and os.path.exists(os.path.join(d, 'memory.swap.max')):
                    write(os.path.join(d, 'memory.swap.max'), 0)
            else:
                write(os.path.join(d, 'memory.limit_in_bytes'), limit)
                if not swap and os.path.exists(os.path.join(d, 'memory.memsw.limit_in_bytes')):
                    write(os.path.join(d, 'memory.memsw.limit_in_bytes'), limit)
                write(os.path.join(d, 'memory.max_usage_in_bytes'), 0)
            return version, d
        except OSError:
            os.rmdir(d)
    return None


# What `--stat` prints from memory.stat, by cgroup version: (key, label, is bytes).
STAT_KEYS = {
    1: [('rss', 'anon', True), ('cache', 'file', True), ('mapped_file', 'file_mapped', True),
        ('swap', 'swap', True), ('workingset_refault_file', 'refault_file', False),
        ('workingset_refault_anon', 'refault_anon', False), ('pgmajfault', 'major_faults', False),
        ('pgfault', 'faults', False)],
    2: [('anon', 'anon', True), ('file', 'file', True), ('file_mapped', 'file_mapped', True),
        ('swap', 'swap', True), ('workingset_refault_file', 'refault_file', False),
        ('workingset_refault_anon', 'refault_anon', False), ('pgmajfault', 'major_faults', False),
        ('pgfault', 'faults', False)],
}


def print_stat(version, d, peak):
    """The cgroup's memory.stat at the end of the run, in the benches' `name<TAB>value<TAB>unit`
    lines, on stderr. Anon and file sizes are what was still charged when the command ended;
    refaults count pages read back after the kernel had dropped them under the cap."""
    path = os.path.join(d, 'memory.stat')
    lines = [f'memlimit.peak\t{(peak or 0) / 1e6:.1f}\tMB']
    if version == 2 and os.path.exists(os.path.join(d, 'memory.swap.peak')):
        lines.append(f'memlimit.swap_peak\t{(read_int(os.path.join(d, "memory.swap.peak")) or 0) / 1e6:.1f}\tMB')
    for key, label, is_bytes in STAT_KEYS[version]:
        v = read_int(path, key)
        if v is None:
            continue
        lines.append(f'memlimit.{label}\t{v / 1e6:.1f}\tMB' if is_bytes
                     else f'memlimit.{label}\t{v}\tcount')
    print('\n'.join(lines), file=sys.stderr)


def run_linux(cmd, limit, swap=False, high=False, stat=False):
    """(exit code, peak bytes or None, limited, hit)."""
    cg = make_cgroup(limit, swap, high)
    if cg is None and high:
        print('memlimit: --high needs a cgroup v2 memory controller this process can write '
              '(cgroup v1 has no memory.high); not run', file=sys.stderr)
        return 2, None, True, False
    if cg is None:
        if shutil.which('systemd-run'):
            scope = ['systemd-run', '--quiet', '--scope', '-p', f'MemoryMax={limit}']
            if not swap:
                scope += ['-p', 'MemorySwapMax=0']
            if os.geteuid() != 0:
                scope.insert(1, '--user')
            probe = subprocess.run(scope + ['true'], capture_output=True)
            if probe.returncode == 0:
                code = subprocess.run(scope + cmd).returncode
                return code, None, True, code in (137, -9)
        return subprocess.run(cmd).returncode, None, False, False
    version, d = cg
    procs = os.path.join(d, 'cgroup.procs')

    def enter():
        write(procs, 0)

    try:
        code = subprocess.run(cmd, preexec_fn=enter).returncode
        if version == 2:
            peak = read_int(os.path.join(d, 'memory.peak'))
            kills = read_int(os.path.join(d, 'memory.events'), 'oom_kill')
        else:
            peak = read_int(os.path.join(d, 'memory.max_usage_in_bytes'))
            kills = read_int(os.path.join(d, 'memory.oom_control'), 'oom_kill')
        hit = bool(kills) or (kills is None and code in (137, -9))
        if stat:
            print_stat(version, d, peak)
        return code, peak, True, hit
    finally:
        for _ in range(50):
            try:
                os.rmdir(d)
                break
            except OSError:
                time.sleep(0.1)


# ---------- Windows ----------

def run_windows(cmd, limit, working_set=False):
    import ctypes
    from ctypes import wintypes

    class Basic(ctypes.Structure):
        _fields_ = [('PerProcessUserTimeLimit', ctypes.c_int64),
                    ('PerJobUserTimeLimit', ctypes.c_int64),
                    ('LimitFlags', wintypes.DWORD),
                    ('MinimumWorkingSetSize', ctypes.c_size_t),
                    ('MaximumWorkingSetSize', ctypes.c_size_t),
                    ('ActiveProcessLimit', wintypes.DWORD),
                    ('Affinity', ctypes.c_size_t),
                    ('PriorityClass', wintypes.DWORD),
                    ('SchedulingClass', wintypes.DWORD)]

    class Extended(ctypes.Structure):
        _fields_ = [('BasicLimitInformation', Basic),
                    ('IoInfo', ctypes.c_uint64 * 6),
                    ('ProcessMemoryLimit', ctypes.c_size_t),
                    ('JobMemoryLimit', ctypes.c_size_t),
                    ('PeakProcessMemoryUsed', ctypes.c_size_t),
                    ('PeakJobMemoryUsed', ctypes.c_size_t)]

    JOB_OBJECT_LIMIT_WORKINGSET = 0x1
    JOB_OBJECT_LIMIT_PROCESS_MEMORY = 0x100
    EXTENDED_LIMIT_INFORMATION = 9
    k32 = ctypes.WinDLL('kernel32', use_last_error=True)
    # Every handle crosses as a HANDLE: without argtypes ctypes passes a Python int as a C
    # int, and the current-process pseudo-handle (-1 as a pointer) does not fit one.
    H, P = wintypes.HANDLE, ctypes.c_void_p
    k32.CreateJobObjectW.argtypes = [P, wintypes.LPCWSTR]
    k32.CreateJobObjectW.restype = H
    k32.GetCurrentProcess.argtypes = []
    k32.GetCurrentProcess.restype = H
    k32.SetInformationJobObject.argtypes = [H, ctypes.c_int, P, wintypes.DWORD]
    k32.AssignProcessToJobObject.argtypes = [H, H]
    k32.QueryInformationJobObject.argtypes = [H, ctypes.c_int, P, wintypes.DWORD, P]
    job = k32.CreateJobObjectW(None, None)
    info = Extended()
    if working_set:
        # A soft-fault test: pages over the cap go to the standby list and come back from
        # memory. The minimum must be below the maximum; 1 MiB is the smallest that is useful.
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_WORKINGSET
        info.BasicLimitInformation.MinimumWorkingSetSize = min(1 << 20, limit // 2)
        info.BasicLimitInformation.MaximumWorkingSetSize = limit
    else:
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY
        info.ProcessMemoryLimit = limit
    ok = job and k32.SetInformationJobObject(
        job, EXTENDED_LIMIT_INFORMATION, ctypes.byref(info),
        ctypes.sizeof(info))
    # This process joins the job, so the command is in it from its first instruction; the
    # limit is per process, and this script holds far less than any limit it is given.
    ok = ok and k32.AssignProcessToJobObject(job, k32.GetCurrentProcess())
    if not ok:
        return subprocess.run(cmd).returncode, None, False, False
    code = subprocess.run(cmd).returncode
    got = Extended()
    k32.QueryInformationJobObject(job, EXTENDED_LIMIT_INFORMATION,
                                  ctypes.byref(got), ctypes.sizeof(got), None)
    peak = got.PeakProcessMemoryUsed or None
    if working_set:
        # Nothing fails over a working-set cap; the peak is commit, not the working set.
        return code, peak, True, False
    # A failed allocation aborts a Rust program: STATUS_STACK_BUFFER_OVERRUN from abort().
    hit = code != 0 and peak is not None and peak > limit * 0.95
    return code, peak, True, hit


def main(argv):
    if '--' not in argv or '--limit' not in argv[:argv.index('--')]:
        print(__doc__)
        return 2
    sep = argv.index('--')
    opts, cmd = argv[:sep], argv[sep + 1:]
    limit = parse_size(opts[opts.index('--limit') + 1])
    log_path = opts[opts.index('--log') + 1] if '--log' in opts else \
        os.path.join(ROOT, '.timings', 'memlimit.tsv')
    if sys.platform == 'win32':
        code, peak, limited, hit = run_windows(cmd, limit, '--working-set' in opts)
    elif sys.platform.startswith('linux'):
        code, peak, limited, hit = run_linux(cmd, limit, swap='--swap' in opts,
                                             high='--high' in opts, stat='--stat' in opts)
    else:
        code, peak, limited, hit = subprocess.run(cmd).returncode, None, False, False
    if code < 0:  # killed by a signal, as a shell reports it
        code = 128 - code
    label = os.path.basename(cmd[0]) if cmd else ''
    if os.environ.get('NEXTEST_TEST_NAME'):  # one test's process, run by cargo-nextest
        label = f"{os.environ.get('NEXTEST_BINARY_ID', label)} {os.environ['NEXTEST_TEST_NAME']}"
    if not limited:
        print(f'memlimit: no memory limit can be set here; {label} ran without one',
              file=sys.stderr)
    elif hit:
        print(f'memlimit: {label} went over its limit of {mb(limit)} '
              f'(peak {mb(peak) if peak else "unknown"})', file=sys.stderr)
        if code == 0:
            code = 1
    elif peak:
        print(f'memlimit: {label} peak {mb(peak)} of {mb(limit)}', file=sys.stderr)
    os.makedirs(os.path.dirname(log_path), exist_ok=True)
    now = datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')
    with open(log_path, 'a') as f:
        f.write(f'{now}\t{label}\t{limit}\t{peak or ""}\t{code}\t{int(limited)}\n')
    return code


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
