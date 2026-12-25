#!/usr/bin/env python3
"""Log and summarize time spent waiting on builds and tests.

Every line of .timings/waits.tsv (not committed) is one timed step, tab separated:
    utc_iso  tier  step  wall_seconds  exit_code  git_short_sha  cold|warm  [cpu_s  rss_mib]
The last two, where present (scripts/check.py's steps), are the CPU seconds of the step's
process tree and its largest process in MiB. scripts/check.py also logs each whole run as tier
`check`, step `fast`, `gate` or `deep`: its wall time, the CPU seconds the machine was busy
and the machine's peak memory in use in MiB.
scripts/check.py, scripts/ptest.py and scripts/timed.sh all append to it.

    scripts/waits.py              totals and the slowest steps, all time
    scripts/waits.py --since 1d   the same for the last day (h, d or w)
"""
import collections, datetime, os, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LOG = os.path.join(ROOT, ".timings", "waits.tsv")


def log(tier, step, seconds, code, cold, cpu=None, rss=None):
    """Append one line. Never raises: losing a timing must not fail a build. `cpu` (CPU
    seconds of the step's process tree) and `rss` (its largest process, MiB) are optional
    columns 8 and 9, left empty where unknown."""
    try:
        sha = subprocess.run(["git", "rev-parse", "--short", "HEAD"], cwd=ROOT,
                             capture_output=True, text=True).stdout.strip() or "-"
        os.makedirs(os.path.dirname(LOG), exist_ok=True)
        now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        with open(LOG, "a") as f:
            f.write(f"{now}\t{tier}\t{step}\t{seconds:.1f}\t{code}\t{sha}\t"
                    f"{'cold' if cold else 'warm'}"
                    + "".join(f"\t{'' if v is None else round(v, 1)}" for v in (cpu, rss))
                    + "\n")
    except OSError:
        pass


def main(argv):
    since = None
    if argv[:1] == ["--since"] and len(argv) > 1:
        n, unit = int(argv[1][:-1]), argv[1][-1]
        since = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(
            **{{"h": "hours", "d": "days", "w": "weeks"}[unit]: n})
    try:
        rows = [l.rstrip("\n").split("\t") for l in open(LOG)]
    except FileNotFoundError:
        print("no timings yet:", LOG)
        return 0
    rows = [r for r in rows if len(r) >= 7 and (since is None or datetime.datetime.strptime(
        r[0], "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=datetime.timezone.utc) >= since)]
    total = collections.defaultdict(lambda: [0, 0.0, 0.0, 0.0, 0])
    for r in rows:
        t = total[(r[1], r[2], r[6])]
        s = float(r[3])
        t[0] += 1; t[1] += s; t[2] = max(t[2], s)
        if len(r) > 7 and r[7]:
            t[3] += float(r[7]); t[4] += 1
    # A `check` row is a whole check.py run, whose steps have rows of their own.
    steps = [r for r in rows if r[1] != "check"]
    print(f"{len(steps)} steps, {sum(float(r[3]) for r in steps) / 60:.1f} min of step time")
    runs = [r for r in rows if r[1] == "check"]
    if runs:
        # Steps overlap since check.py runs them side by side (and ptest/mpool lines sit
        # inside a step's), so the waiting is the check runs' own wall time.
        print(f"{len(runs)} check.py runs, {sum(float(r[3]) for r in runs) / 60:.1f} min waited")
    print(f"{'tier':8} {'step':24} {'kind':5} {'runs':>5} {'total s':>8} {'mean s':>7} {'max s':>6}"
          f" {'CPU-s/run':>9}")
    for (tier, step, kind), (n, s, mx, cpu, nc) in sorted(total.items(), key=lambda kv: -kv[1][1]):
        print(f"{tier:8} {step[:24]:24} {kind:5} {n:5} {s:8.0f} {s / n:7.1f} {mx:6.0f}"
              f" {f'{cpu / nc:9.0f}' if nc else '':>9}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
