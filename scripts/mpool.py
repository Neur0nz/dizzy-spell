#!/usr/bin/env python3
"""Run Miri on the unsafe modules one test per process, a few processes at a time.

    scripts/mpool.py [--jobs N] FORM...

Each FORM is `NAME=TARGET_DIR=PACKAGE=FILTER,FILTER...`, optionally with `=RUSTFLAGS` after
it, for example `scalar=target/miri=index-names=scan::,vector::`; an empty filter list runs
every unit test of the package. The forms are built one after another,
their tests listed with `--list`, and then every (form, test) pair runs as its own
`cargo miri test -- --exact NAME`, longest first, on N workers (default: the CPU count).

Why: Miri interprets on one thread per process, so `cargo miri test` runs a module's tests
one after another however many cores there are. On 2026-12-06 (4 cores) the gate's two forms
side by side took 267 s; the scalar form's 13 tests took 82 s on four workers, bounded by
its slowest test. This is what `cargo miri nextest run` does, without needing nextest.
What it gives up: one process per test cannot see a data race between two tests on shared
state (the Miri README's note on nextest); the tests here share none.

The order is longest first by the durations of the last run (kept in each form's target
directory, not committed), with SLOW as the order before any run, as in a fresh checkout.
Each run is logged in .timings/waits.tsv as tier `mpool`.
"""
import json, os, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "scripts"))
from waits import log  # noqa: E402

MIRI = ["cargo", "+nightly", "miri", "test", "--lib", "-q"]
# The tests that bound the run (2026-12-06, seconds under Miri): start them first.
SLOW = {"scan::tests::names_and_matches_cross_block_boundaries": 77,
        "scan::tests::every_short_name_and_query_at_every_alignment": 59,
        "scan::tests::early_stop_returns_false_and_reports_in_order": 10}


def form_env(target, flags):
    e = dict(os.environ)
    e["CARGO_TARGET_DIR"] = target
    e.setdefault("PROPTEST_SCALE", "0.02")
    if flags:
        e["RUSTFLAGS"] = flags
    return e


def main(argv):
    jobs = os.cpu_count() or 2
    if "--jobs" in argv:
        i = argv.index("--jobs")
        jobs = int(argv[i + 1])
        del argv[i:i + 2]
    if not argv:
        print(__doc__)
        return 2
    t0 = time.monotonic()
    work, past = [], {}
    for spec in argv:
        name, target, package, filters, *rest = spec.split("=", 4)
        env = form_env(os.path.join(ROOT, target), rest[0] if rest else "")
        miri = MIRI + ["-p", package]
        listed = subprocess.run(miri + ["--", "--list", *filter(None, filters.split(","))], cwd=ROOT,
                                env=env, stdout=subprocess.PIPE, text=True)
        if listed.returncode != 0:
            print(f"mpool: building or listing the {name} form failed")
            return listed.returncode
        tests = [l[:-len(": test")] for l in listed.stdout.splitlines() if l.endswith(": test")]
        hist = os.path.join(env["CARGO_TARGET_DIR"], "mpool-durations.json")
        try:
            with open(hist) as f:
                past[name] = json.load(f)
        except (OSError, ValueError):
            past[name] = {}
        work += [(name, t, (miri, env), hist) for t in tests]
    if not work:
        print("mpool: no tests matched")
        return 1
    guess = lambda w: past[w[0]].get(w[1], SLOW.get(w[1], 0))
    work.sort(key=guess, reverse=True)
    build = time.monotonic() - t0
    print(f"mpool: {len(work)} tests in {len(argv)} form(s) on {jobs} workers "
          f"(built and listed in {build:.1f}s)", flush=True)

    def run(w):
        name, test, (miri, env), _ = w
        s = time.monotonic()
        p = subprocess.run(miri + ["--", "--exact", test], cwd=ROOT, env=env,
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        secs = time.monotonic() - s
        print(f"{secs:6.1f}s  {name:7} {test}{'' if p.returncode == 0 else '  FAILED'}",
              flush=True)
        return name, test, secs, p.returncode, p.stdout

    with ThreadPoolExecutor(max_workers=jobs) as ex:
        results = list(ex.map(run, work))
    failed = [r for r in results if r[3] != 0]
    for name, test, _, _, out in failed:
        print(f"\n---- {name} {test}\n{out}")
    for name in past:
        hist = next(w[3] for w in work if w[0] == name)
        times = {t: round(s, 1) for n, t, s, c, _ in results if n == name and c == 0}
        try:
            with open(hist, "w") as f:
                json.dump({**past[name], **times}, f, indent=0, sort_keys=True)
        except OSError:
            pass
    wall = time.monotonic() - t0
    log("mpool", "run", wall, 1 if failed else 0, False)
    print(f"mpool: {len(results)} tests, {len(failed)} failed, {wall:.1f}s "
          f"({sum(r[2] for r in results):.0f}s of Miri in all)")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
