#!/usr/bin/env python3
"""Build every test binary once, then run them side by side instead of one after another.

`cargo test` runs its test binaries one at a time, so the wall time is the sum of the
binaries. This runs them at once, so it is closer to the slowest one. Each run is
logged with scripts/timed.sh's format in .timings/waits.tsv.

    scripts/ptest.py [cargo test args...] [-- test-binary args...]

Examples: scripts/ptest.py -p index-core      scripts/ptest.py --release -- --skip soak

`--memlimit SIZE` (for example 2G) runs each test binary under an operating-system memory
limit of SIZE with scripts/memlimit.py, the gate's oracle that no test process grows past it,
and prints each binary's peak.

With no target selection it builds `--tests` (lib, bins and integration tests), not the
examples that a bare `cargo test` also builds: they are benchmarks with no tests, and in an
optimized profile linking them costs more than the tests (46 s of 116 s on 2026-12-04).
`cargo clippy --all-targets` at the gate still compiles them.

With cargo-nextest installed (`cargo install --locked cargo-nextest`), the tests run through
it instead (.config/nextest.toml): one queue of single-test processes across every binary,
eight at a time on four cores, longest first, the tests that hold hundreds of MiB at most
three at once, and the slowest tests listed at the end. `--memlimit` then holds each test's
own process to SIZE. A cargo `--profile NAME` picks the nextest profile of the same name when
the config has one (`gate`), else `default`. PTEST_NEXTEST=0 keeps the binaries-side-by-side
runner below, which is also what runs where cargo-nextest is missing.
"""
import json, os, re, shutil, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "scripts"))
from target import target_env, temp_dir  # noqa: E402
from waits import log  # noqa: E402

TARGET_FLAGS = {"--lib", "--bin", "--bins", "--test", "--tests", "--example", "--examples",
                "--bench", "--benches", "--all-targets", "--doc"}


def wait_for_warm_build():
    """Wait for the cloud session's warm build (.claude/hooks/session-start.sh), if one runs.

    It builds the debug test binaries in its own directory and moves them into target/ when it
    ends. A test build started meanwhile would build the same crates again beside it, on the
    same cores, so waiting for it and reusing what it built is quicker."""
    lock = os.path.join(ROOT, ".timings", "warm-session.lock")
    if not os.path.exists(lock):
        return
    import fcntl
    with open(lock) as f:
        try:
            fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return
        except BlockingIOError:
            pass
        print("ptest: waiting for the session's warm build to finish "
              "(.timings/warm-session.log)", file=sys.stderr)
        t = time.monotonic()
        fcntl.flock(f, fcntl.LOCK_EX)
        log("ptest", "warm-wait", time.monotonic() - t, 0, True)


def nextest_profiles():
    try:
        with open(os.path.join(ROOT, ".config", "nextest.toml"), encoding="utf-8") as f:
            return set(re.findall(r"^\[profile\.([\w-]+)\]", f.read(), re.M))
    except OSError:
        return set()


def use_nextest():
    return os.environ.get("PTEST_NEXTEST", "1") != "0" and shutil.which("cargo-nextest")


def host_triple():
    out = subprocess.run(["rustc", "-vV"], cwd=ROOT, capture_output=True, text=True).stdout
    return next(l.split(": ", 1)[1] for l in out.splitlines() if l.startswith("host: "))


def run_nextest(cargo_args, bin_args, limit, env, cold):
    """The same run through cargo-nextest. Returns its exit code."""
    args, profile = [], "default"
    i = 0
    while i < len(cargo_args):
        a = cargo_args[i]
        if a == "--profile" or a.startswith("--profile="):
            name = a.split("=", 1)[1] if "=" in a else cargo_args[i + 1]
            i += 1 if "=" in a else 2
            args += ["--cargo-profile", name]
            if name in nextest_profiles():
                profile = name
            continue
        args.append(a)
        i += 1
    if limit:
        # Cargo's target runner, which nextest puts in front of every test process. TOML
        # array form, so paths with spaces survive.
        runner = [sys.executable, os.path.join(ROOT, "scripts", "memlimit.py"), "--limit",
                  limit, "--"]
        args += ["--config", f"target.{host_triple()}.runner={json.dumps(runner)}"]
    memlog = os.path.join(ROOT, ".timings", "memlimit.tsv")
    seen = os.path.getsize(memlog) if os.path.exists(memlog) else 0
    t0, wall0 = time.monotonic(), time.time()
    p = subprocess.run(["cargo", "nextest", "run", "-P", profile, "--no-tests=warn",
                        "--hide-progress-bar", *args, *(["--", *bin_args] if bin_args else [])],
                       cwd=ROOT, env=env)
    secs = time.monotonic() - t0
    log("ptest", "nextest", secs, p.returncode, cold)
    report(os.path.join(env.get("CARGO_TARGET_DIR") or os.path.join(ROOT, "target"),
                        "nextest", profile, "junit.xml"), memlog if limit else None, seen, wall0)
    print(f"nextest profile {profile}, total {secs:.1f}s (build and run)")
    return p.returncode


def report(junit, memlog, seen, since, n=10):
    """The slowest tests of the run, and with a memory limit the largest peaks."""
    import xml.etree.ElementTree as ET
    try:
        if os.path.getmtime(junit) < since:  # no run wrote it this time (a failed build)
            raise OSError
        cases = [(float(c.get("time") or 0), s.get("name"), c.get("name"))
                 for s in ET.parse(junit).getroot().iter("testsuite")
                 for c in s.iter("testcase")]
    except (OSError, ET.ParseError):
        cases = []
    if cases:
        cases.sort(reverse=True)
        print(f"slowest of {len(cases)} tests ({sum(c[0] for c in cases):.0f} test-seconds):")
        for secs, binary, name in cases[:n]:
            print(f"  {secs:6.1f}s  {binary} {name}")
    if memlog and os.path.exists(memlog):
        with open(memlog, encoding="utf-8") as f:
            f.seek(seen)
            rows = [l.rstrip("\n").split("\t") for l in f]
        # One row per test process (the label names the test); `--list` calls have none.
        rows = [r for r in rows if len(r) >= 6 and " " in r[1]]
        # Checked before dropping rows with no peak: where no limit can be set, memlimit.py
        # logs no peak, and nextest shows its warning only for a failed test.
        unlimited = sum(r[5] == "0" for r in rows)
        if unlimited:
            print(f"{unlimited} TEST PROCESSES RAN WITHOUT A MEMORY LIMIT")
        rows = sorted((r for r in rows if r[3]), key=lambda r: -int(r[3]))
        if rows:
            print(f"largest memory peaks of {len(rows)} test processes (page cache included):")
            for r in rows[:n]:
                print(f"  {int(r[3]) / (1 << 20):6.0f} MiB of {int(r[2]) / (1 << 20):.0f}  {r[1]}")


def main(argv):
    if "--" in argv:
        i = argv.index("--")
        cargo_args, bin_args = argv[:i], argv[i + 1:]
    else:
        cargo_args, bin_args = argv, []
    runner, limit = [], None
    if "--memlimit" in cargo_args:
        i = cargo_args.index("--memlimit")
        limit = cargo_args[i + 1]
        runner = [sys.executable, os.path.join(ROOT, "scripts", "memlimit.py"), "--limit",
                  limit, "--"]
        del cargo_args[i:i + 2]
    if not any(a.split("=")[0] in TARGET_FLAGS for a in cargo_args):
        cargo_args = [*cargo_args, "--tests"]
    env, target = target_env()
    wait_for_warm_build()
    cold = not os.path.isdir(os.path.join(ROOT, target))
    if use_nextest():
        return run_nextest(cargo_args, bin_args, limit, env, cold)
    t0 = time.monotonic()
    build = subprocess.run(
        ["cargo", "test", "--no-run", "--message-format=json-render-diagnostics", *cargo_args],
        cwd=ROOT, stdout=subprocess.PIPE, text=True, env=env)
    bins = []
    for line in build.stdout.splitlines():
        try:
            m = json.loads(line)
        except ValueError:
            continue
        if m.get("reason") == "compiler-artifact" and m.get("executable") and m["profile"]["test"]:
            bins.append((m["target"]["name"], m["target"]["kind"][0], m["executable"]))
    log("ptest", "build", time.monotonic() - t0, build.returncode, cold)
    if build.returncode != 0:
        return build.returncode

    def run(b):
        name, kind, exe = b
        # Each binary gets a temporary folder of its own. The ingest tests compare the times
        # of the folders above their roots before and after a catch-up, retrying when one
        # moved; with every binary making and removing folders in one /tmp, and the machine
        # shared with other gate steps, all ten tries saw /tmp move (2026-12-06).
        tmp = temp_dir(f"ptest-{kind}-{name}-")
        e = dict(env, TMPDIR=tmp, TMP=tmp, TEMP=tmp)
        s = time.monotonic()
        try:
            p = subprocess.run([*runner, exe, *bin_args], cwd=ROOT, stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT, text=True, env=e)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
        return name, kind, time.monotonic() - s, p.returncode, p.stdout

    t1 = time.monotonic()
    failed = 0
    with ThreadPoolExecutor(max_workers=max(1, len(bins))) as ex:
        for name, kind, secs, code, out in ex.map(run, bins):
            summary = [l for l in out.splitlines() if l.startswith("test result")]
            notes = [l for l in out.splitlines() if l.startswith("memlimit:")]
            mem = [l.split(" peak ", 1)[1] for l in notes if " peak " in l]
            unlimited = runner and any("no memory limit" in l for l in notes)
            print(f"{secs:6.1f}s  {kind}:{name}  {summary[-1] if summary else ''}"
                  f"{'  peak ' + mem[-1] if mem else ''}"
                  f"{'  RAN WITHOUT A MEMORY LIMIT' if unlimited else ''}")
            if code != 0:
                failed += 1
                print(out)
    log("ptest", "run", time.monotonic() - t1, 1 if failed else 0, cold)
    print(f"{len(bins)} test binaries, {failed} failed, run {time.monotonic() - t1:.1f}s,"
          f" total {time.monotonic() - t0:.1f}s")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
