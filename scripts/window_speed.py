"""The window's speed test: a scripted session in the real window, with its work counted.

Usage, from the repository root (Linux, with Xvfb and xdotool: apt-get install xvfb xdotool):
    python scripts/window_speed.py                  # run once and print the table
    python scripts/window_speed.py --profile gate   # the same with times worth reading
    python scripts/window_speed.py --check          # compare the counts with the baseline
    python scripts/window_speed.py --update         # rewrite bench/window_baseline.json, from three runs
    python scripts/window_speed.py --spans OUT.tsv  # also save every span, for a closer look
    python scripts/window_speed.py --self-test      # the decoder and the comparison alone

It makes a small tree of files, opens the app on it on a screen of its own (Xvfb), and types,
moves through the results, scrolls, opens Settings, changes files and opens a second window.
For each part it prints, per window, the frames drawn, and the messages handled, the slowest
single step on the window's thread and what that step was. The settings, index and history of
whoever runs it are not touched: the app gets a home of its own.

The numbers come from iced's own timing hooks, which the window crate has compiled in with
`--features iced/debug`: the app sends every update, view, layout, draw and present to the
address in ICED_BEACON_SERVER_ADDRESS, where Comet, iced's viewer, or this script listens
(docs/perf/window.md).

The check fails on counts, which hardly move between runs, never on times: a part that draws
more frames or handles more messages than its baseline allows (`allowed`), a window that never
comes to rest, or one that draws while another is scrolled. Animations are off
(DIZZY_MOTION=off), since how many frames one takes depends on the machine. Fewer is told of,
so that the baseline can be refreshed.
"""

import argparse
import json
import os
import re
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from target import target_env  # noqa: E402

BASELINE = 'bench/window_baseline.json'
STAGES = ['boot', 'update', 'view', 'layout', 'interact', 'draw', 'present', 'prepare', 'render',
          'custom']
# The window is at rest once it has sent nothing for this long.
QUIET = 0.8
# A part of the session that has not come to rest by then never will.
PATIENCE = 15.0


# --- What the app sends: iced_beacon 0.14.0's messages, each its length and bincode 1.

class Reader:
    def __init__(self, data):
        self.data, self.at = data, 0

    def take(self, form):
        v = struct.unpack_from('<' + form, self.data, self.at)
        self.at += struct.calcsize('<' + form)
        return v[0] if len(v) == 1 else v

    def text(self):
        n = self.take('Q')
        s = self.data[self.at:self.at + n].decode('utf-8', 'replace')
        self.at += n
        return s


def decode(data):
    """An event as (kind, time, stage or None, window or None, value), or None for one that is
    not needed. The value is a finished span's milliseconds or a logged message's text."""
    r = Reader(data)
    if r.take('I') != 1:  # Message::EventLogged
        return None
    secs, nanos = r.take('QI')
    at = secs + nanos / 1e9
    kind = r.take('I')
    if kind == 3:  # MessageLogged
        r.take('Q')
        return 'message', at, None, None, r.text()
    if kind != 2:  # SpanFinished
        return None
    stage = STAGES[r.take('I')]
    window = None
    if stage in ('view', 'layout', 'interact', 'draw', 'present'):
        window = r.take('Q')
    elif stage in ('prepare', 'render'):
        r.take('I')
    elif stage == 'custom':
        r.text()
    secs, nanos = r.take('QI')
    return 'span', at, stage, window, secs * 1e3 + nanos / 1e6


def name_of(message):
    """A message's name without what it carries: `To(Id(1), QueryChanged("x"))` is
    QueryChanged."""
    m = re.match(r'To\(Id\(\d+\), (\w+)', message)
    return m.group(1) if m else re.match(r'\w*', message).group(0)


class Listener:
    """Takes one app's connection and keeps its spans in order."""

    def __init__(self):
        self.server = socket.create_server(('127.0.0.1', 0))
        self.address = '127.0.0.1:%d' % self.server.getsockname()[1]
        self.lock = threading.Lock()
        self.spans = []  # (time it came, stage, window, ms, message name)
        self.last = time.monotonic()
        self.error = None
        threading.Thread(target=self.run, daemon=True).start()

    def run(self):
        try:
            conn, _ = self.server.accept()
            f = conn.makefile('rb')
            said = ''
            while True:
                head = f.read(8)
                if len(head) < 8:
                    return
                got = decode(f.read(struct.unpack('>Q', head)[0]))
                if got is None:
                    continue
                kind, _, stage, window, value = got
                with self.lock:
                    self.last = time.monotonic()
                    if kind == 'message':
                        said = name_of(value)
                    else:
                        what = said if stage == 'update' else ''
                        self.spans.append((self.last, stage, window, value, what))
        except Exception as e:  # Whatever it is, this thread must not end without a word.
            self.error = e

    def rest(self, what):
        """Wait until the app has been still for QUIET."""
        start = time.monotonic()
        while True:
            now = time.monotonic()
            with self.lock:
                still = now - max(self.last, start)
            if self.error:
                raise Failed(f'{what}: the app sent what this script cannot read '
                             f'({self.error!r}); did iced change version?')
            if still >= QUIET:
                return
            if now - start > PATIENCE:
                with self.lock:
                    late = [s for s in self.spans if s[0] > now - 1]
                raise Failed(f'{what}: never came to rest; {len(late)} steps in the last second, '
                             f'messages {sorted({s[4] for s in late if s[4]})}')
            time.sleep(0.05)


class Failed(Exception):
    pass


# --- The session.

def tree(root):
    """The files the session searches: 2,400, the same names and times on every run."""
    kinds = ['txt', 'pdf', 'docx', 'png', 'rs', 'xlsx', 'mp4', 'zip']
    for d in range(24):
        folder = os.path.join(root, f'team-{d % 4}', f'board-{d}')
        os.makedirs(folder)
        for i in range(100):
            path = os.path.join(folder, f'report-{d}-{i}-notes.{kinds[i % len(kinds)]}')
            with open(path, 'w') as f:
                f.write('x' * (i + 1))
            os.utime(path, (1_700_000_000 + d * 100 + i,) * 2)


class Session:
    def __init__(self, binary, work):
        self.work, self.procs, self.marks = work, [], []
        self.files = os.path.join(work, 'files')
        tree(self.files)
        home = os.path.join(work, 'home')
        os.mkdir(home, 0o700)
        self.listener = Listener()
        try:
            self.open(binary, home)
        except BaseException:
            self.close()
            raise

    def open(self, binary, home):
        read, write = os.pipe()
        self.start(['Xvfb', '-displayfd', str(write), '-screen', '0', '1900x1000x24',
                    '-nolisten', 'tcp'], pass_fds=[write])
        os.close(write)
        with os.fdopen(read) as f:
            display = f.readline().strip()
        if not display:
            raise Failed('Xvfb did not start')
        keep = {k: v for k, v in os.environ.items()
                if k in ('PATH', 'LANG', 'LD_LIBRARY_PATH', 'RUST_BACKTRACE')}
        self.env = dict(keep, DISPLAY=':' + display, HOME=home, XDG_RUNTIME_DIR=home,
                        XDG_DATA_HOME=home + '/data', XDG_CONFIG_HOME=home + '/config',
                        XDG_CACHE_HOME=home + '/cache', ICED_BACKEND='tiny-skia',
                        ICED_BEACON_SERVER_ADDRESS=self.listener.address, DIZZY_MOTION='off',
                        DIZZY_NO_DESK='1', DIZZY_THEME='light', DIZZY_WIDTH='900',
                        DIZZY_HEIGHT='800')
        self.log = os.path.join(self.work, 'app.log')
        with open(self.log, 'w') as log:
            self.app = self.start([binary, self.files], env=self.env, stderr=log)

    def start(self, argv, **kw):
        kw.setdefault('stderr', subprocess.DEVNULL)
        # In this script's process group, which check.py stops as one.
        p = subprocess.Popen(argv, stdout=subprocess.DEVNULL, **kw)
        self.procs.append(p)
        return p

    def close(self):
        for p in reversed(self.procs):
            if p.poll() is None:
                p.send_signal(signal.SIGTERM)
                try:
                    p.wait(5)
                except subprocess.TimeoutExpired:
                    p.kill()
                    p.wait()
        self.listener.server.close()

    def x(self, *args):
        try:
            r = subprocess.run(['xdotool', *map(str, args)], env=self.env, capture_output=True,
                               text=True, timeout=20)
        except subprocess.TimeoutExpired:
            raise Failed(f'xdotool {args[0]}: no answer') from None
        # A search that finds no window yet fails too.
        if r.returncode and args[0] != 'search':
            raise Failed(f'xdotool {" ".join(map(str, args))}: {r.stderr.strip()}')
        return r.stdout.split()

    def alive(self):
        if self.app.poll() is not None:
            with open(self.log) as f:
                raise Failed(f'the app ended ({self.app.returncode}):\n{f.read()[-2000:]}')

    def window(self, title):
        for _ in range(100):
            self.alive()
            found = self.x('search', '--onlyvisible', '--name', title)
            if found:
                return found[-1]
            time.sleep(0.1)
        raise Failed(f'no window called {title!r} showed')

    def key(self, *keys):
        for k in keys:
            self.x('key', k)
            time.sleep(0.12)

    def part(self, name, act):
        """Do one part of the session and wait until the window rests."""
        begin = time.monotonic()
        act()
        self.listener.rest(name)
        self.alive()
        self.marks.append((name, begin, time.monotonic()))

    def left_alone(self):
        """Wait out the readings of the app's own use that follow the last thing that happened
        (`EVERY` and `QUIET` in crates/ui/src/usage.rs): after them, nothing at all may."""
        time.sleep(3 * 4 + 1)
        self.listener.rest('left alone')

    def play(self):
        main = self.window('^Dizzy Spell$')
        self.x('windowmove', main, 0, 0)
        # No window manager runs, so nothing else gives a window the keyboard.
        self.x('windowfocus', main)
        self.listener.rest('start')
        time.sleep(1.5)  # Icons and the first index settle in steps.
        self.listener.rest('start')
        over = lambda y: self.x('mousemove', 300, y)

        self.left_alone()
        self.part('idle, first view', lambda: time.sleep(1.5))
        self.part('type', lambda: self.key(*'report'))
        self.left_alone()
        self.part('idle, results', lambda: time.sleep(1.5))
        self.part('arrow keys', lambda: self.key(*['Down'] * 10))
        self.left_alone()
        # A reading that said the same as the one before put the window's view away without a
        # frame (`parked` in vendor/iced_winit); the first event after it builds the view again.
        over(180)
        self.listener.rest('pointer')
        self.part('pointer over rows', lambda: [(over(200 + 40 * i), time.sleep(0.1))
                                                for i in range(10)])
        self.part('wheel', lambda: [(self.x('click', 5), time.sleep(0.1)) for _ in range(10)])
        self.part('open actions menu', lambda: self.key('ctrl+k'))
        self.left_alone()
        self.part('idle, menu', lambda: time.sleep(1.5))
        self.part('close actions menu', lambda: self.key('Escape'))
        self.part('open settings', lambda: self.key('ctrl+comma'))
        self.part('close settings', lambda: self.key('Escape'))
        self.part('files change', lambda: self.change('one'))
        self.part('open disk space', lambda: self.key('ctrl+shift+d'))
        second = self.window('^Disk space$')
        self.x('windowmove', second, 950, 0)
        self.x('windowfocus', main)
        over(400)
        self.listener.rest('second window')
        time.sleep(1.5)
        self.listener.rest('second window')
        self.part('wheel, two windows', lambda: [(self.x('click', 5), time.sleep(0.1))
                                                 for _ in range(10)])

    def change(self, name):
        with open(os.path.join(self.files, f'report-new-{name}.txt'), 'w') as f:
            f.write('x')
        time.sleep(2)  # Longer than the app gathers changes for.


def summary(spans, marks):
    """Per part: frames by window (in the order they opened), messages, and the slowest step."""
    order = []
    for _, stage, window, _, _ in spans:
        if window is not None and window not in order:
            order.append(window)
    out = {}
    for name, begin, end in marks:
        mine = [s for s in spans if begin <= s[0] < end]
        frames = [sum(1 for s in mine if s[1] == 'present' and s[2] == w) for w in order]
        slow = max(mine, key=lambda s: s[3], default=None)
        out[name] = {
            'frames': frames[0] if frames else 0,
            'other_frames': sum(frames[1:]),
            'messages': sum(1 for s in mine if s[1] == 'update'),
            'views': sum(1 for s in mine if s[1] == 'view'),
            'busy_ms': round(sum(s[3] for s in mine), 1),
            'slowest_ms': round(slow[3], 1) if slow else 0.0,
            'slowest': (f'{slow[1]} {slow[4]}'.strip() if slow else ''),
        }
    return out


COUNTS = ['frames', 'other_frames', 'messages', 'views']


def allowed(base):
    """The most a count may be against its baseline: a fifth more, and three for steps that
    fall together or apart by a few ms. Nothing where the baseline has nothing: an idle window,
    or one beside the one in use, has no reason to draw."""
    return 0 if base == 0 else base + max(3, base // 5)


def compare(base, run):
    """(what fails, what got better), each as sentences."""
    worse, better = [], []
    for part, want in base.items():
        got = run.get(part)
        if got is None:
            worse.append(f'{part}: not in this run')
            continue
        for c in COUNTS:
            if got[c] > allowed(want[c]):
                worse.append(f'{part}: {got[c]} {c}, baseline {want[c]} '
                             f'(at most {allowed(want[c])})')
            elif want[c] and not got[c]:
                worse.append(f'{part}: no {c} at all, baseline {want[c]}; if they are really '
                             f'gone, --update')
            elif got[c] < want[c] - max(3, want[c] // 5):
                better.append(f'{part}: {got[c]} {c}, baseline {want[c]}')
    worse += [f'{part}: not in the baseline' for part in run if part not in base]
    return worse, better


def show(run):
    print(f'{"part":22}{"frames":>8}{"other":>7}{"messages":>10}{"views":>7}{"busy ms":>9}'
          f'{"slowest":>9}  step')
    for part, r in run.items():
        print(f'{part:22}{r["frames"]:>8}{r["other_frames"]:>7}{r["messages"]:>10}{r["views"]:>7}'
              f'{r["busy_ms"]:>9}{r["slowest_ms"]:>9}  {r["slowest"]}')


def build(profile):
    env, target = target_env()
    subprocess.run(['cargo', 'build', '--profile', profile, '-p', 'dizzy-ui', '--features',
                    'iced/debug', '-q'], check=True, env=env)
    # Its own name, so that a build without the hooks does not replace it, nor it that one.
    built = os.path.join(target, profile, 'dizzy-spell')
    mine = os.path.join(target, profile, 'dizzy-spell-timed')
    shutil.copy2(built, mine)
    return os.path.abspath(mine)


def once(binary, spans=None):
    work = tempfile.mkdtemp(prefix='dizzy-window-')
    session = None
    try:
        session = Session(binary, work)
        session.play()
        with session.listener.lock:
            got = list(session.listener.spans)
        if spans:
            with open(spans, 'w') as f:
                for at, stage, window, ms, what in got:
                    f.write(f'{at:.6f}\t{stage}\t{window or ""}\t{ms:.3f}\t{what}\n')
        return summary(got, session.marks)
    finally:
        if session:
            session.close()
        shutil.rmtree(work, ignore_errors=True)


def self_test():
    def event(kind, body):
        return struct.pack('<IQI', 1, 100, 500_000_000) + struct.pack('<I', kind) + body
    said = 'To(Id(1), QueryChanged("my secret"))'.encode()
    got = decode(event(3, struct.pack('<QQ', 7, len(said)) + said))
    assert got == ('message', 100.5, None, None, said.decode()), got
    assert name_of(got[4]) == 'QueryChanged'
    assert name_of('EngineChanged') == 'EngineChanged'
    assert name_of('Frame(Id(3), Instant { tv_sec: 1 })') == 'Frame'
    got = decode(event(2, struct.pack('<IQQI', 6, 9, 0, 2_500_000)))
    assert got == ('span', 100.5, 'present', 9, 2.5), got
    got = decode(event(2, struct.pack('<IIQI', 7, 3, 1, 0)))
    assert got == ('span', 100.5, 'prepare', None, 1000.0), got
    assert decode(event(1, struct.pack('<I', 1))) is None
    assert decode(struct.pack('<IQI', 2, 1, 1)) is None

    spans = [(1.0, 'update', None, 2.0, 'Wheel'), (1.1, 'view', 5, 0.5, ''),
             (1.2, 'present', 5, 3.0, ''), (1.3, 'present', 8, 1.0, ''),
             (2.5, 'present', 5, 9.0, '')]
    run = summary(spans, [('a', 0.5, 2.0), ('b', 3.0, 4.0)])
    assert run['a'] == {'frames': 1, 'other_frames': 1, 'messages': 1, 'views': 1,
                        'busy_ms': 6.5, 'slowest_ms': 3.0, 'slowest': 'present'}, run
    assert run['b']['frames'] == 0 and run['b']['slowest'] == ''

    nothing = {k: dict.fromkeys(COUNTS, 0) for k in ('a', 'idle')}
    base = {'a': dict.fromkeys(COUNTS, 10), 'idle': dict.fromkeys(COUNTS, 0)}
    same = {k: dict(v) for k, v in base.items()}
    assert compare(base, same) == ([], [])
    assert len(compare(base, nothing)[0]) == len(COUNTS)
    same['a']['frames'] = 13
    assert compare(base, same) == ([], [])
    same['a']['frames'], same['idle']['other_frames'] = 14, 1
    assert len(compare(base, same)[0]) == 2
    same['a']['frames'], same['idle']['other_frames'] = 5, 0
    assert compare(base, same)[0] == [] and len(compare(base, same)[1]) == 1
    del same['a']
    assert len(compare(base, same)[0]) == 1


def main():
    p = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    p.add_argument('--profile', default='ui-test')
    p.add_argument('--check', action='store_true')
    p.add_argument('--update', action='store_true')
    p.add_argument('--spans', metavar='OUT.tsv')
    p.add_argument('--self-test', action='store_true')
    a = p.parse_args()
    if a.self_test:
        self_test()
        return 0
    # Stopped by check.py, it still stops what it started and removes its folder.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    missing = [t for t in ('Xvfb', 'xdotool') if not shutil.which(t)]
    if missing:
        print(f'window_speed: needs {" and ".join(missing)}', file=sys.stderr)
        return 2
    binary = build(a.profile)
    base = None
    if a.check:
        with open(BASELINE) as f:
            base = json.load(f)
    worse = []
    # A second run only when the first fails: a machine busy with other checks can make one
    # step fall apart into several, but not the same way twice.
    for left in (1, 0) if a.check else (0,):
        try:
            run = once(binary, a.spans)
        except Failed as e:
            print(f'window_speed: {e}', file=sys.stderr)
            worse = [str(e)]
            if left:
                continue
            return 1
        show(run)
        if not a.check:
            break
        worse, better = compare(base, run)
        for b in better:
            print(f'better: {b} (refresh with --update)')
        if not worse:
            break
        for w in worse:
            print(f'WORSE: {w}')
    if a.update:
        # The most of three runs: opening a window takes a few steps more or less.
        runs = [run, once(binary), once(binary)]
        most = {part: {c: max(r[part][c] for r in runs) for c in COUNTS} for part in run}
        with open(BASELINE, 'w') as f:
            json.dump(most, f, indent=2)
            f.write('\n')
    return 1 if worse else 0


if __name__ == '__main__':
    sys.exit(main())
