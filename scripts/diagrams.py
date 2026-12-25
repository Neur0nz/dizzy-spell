"""Draw the diagrams and charts of the docs as SVG files, into docs/images/how/.

    python scripts/diagrams.py          # write them all
    python scripts/diagrams.py --check  # fail if one differs from what this would write

Each `fig_...` function below draws one. The colours are the app's (docs/design/tokens.json), with
the dark ones behind a media query, so that a file works as an image on GitHub in either theme.
scripts/site.py puts the drawings straight into the pages instead, where the site's own colours and
fonts apply. The charts' numbers are in docs/perf/results.json, which docs/perf/results.md explains.

Rules the drawings keep: lines run straight or turn by right angles, no line passes behind a box it
does not touch, and the accent marks one or two things, the ones the picture is about.
"""

import json
import math
import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, 'docs', 'images', 'how')

# The classes of the drawings. site.py writes these into a style sheet of the site.
CSS = '''\
.dg text { font: 400 13px "IBM Plex Sans", system-ui, "Segoe UI", sans-serif; fill: var(--ink-muted); }
.dg .n { font-weight: 600; font-size: 14px; fill: var(--ink); }
.dg .h { font-weight: 600; font-size: 13px; fill: var(--ink); }
.dg .s { font-size: 12px; }
.dg .m { font-family: "IBM Plex Mono", ui-monospace, Consolas, monospace; font-size: 12.5px; }
.dg .mk { font-family: "IBM Plex Mono", ui-monospace, Consolas, monospace; font-size: 12.5px; fill: var(--ink); }
.dg .on { fill: var(--on-spell); }
.dg .inv { fill: var(--surface); }
.dg .c { text-anchor: middle; }
.dg .e { text-anchor: end; }
.dg .paper { fill: var(--surface); }
.dg .box { fill: var(--surface-raised); stroke: var(--border-strong); }
.dg .in { fill: var(--surface); stroke: var(--border-strong); }
.dg .key { fill: var(--spell-soft); stroke: var(--spell); stroke-width: 1.5; }
.dg .fill { fill: var(--spell-fill); }
.dg .soft { fill: var(--spell-soft); }
.dg .cell { fill: var(--surface-sunken); }
.dg .dim { fill: var(--border-strong); }
.dg .group { fill: none; stroke: var(--border-strong); stroke-dasharray: 5 4; }
.dg .line { fill: none; stroke: var(--ink-faint); stroke-width: 1.5; }
.dg .lead { fill: none; stroke: var(--spell); stroke-width: 2; }
.dg .grid { fill: none; stroke: var(--hairline); }
.dg .head { fill: var(--ink-faint); }
.dg .ring { stroke: var(--surface); stroke-width: 2; }
'''

USED = ('surface', 'surface-raised', 'surface-sunken', 'hairline', 'border-strong', 'ink', 'ink-muted',
        'ink-faint', 'spell', 'spell-fill', 'on-spell', 'spell-soft')


def variables():
    """The colours, for a file that stands alone."""
    with open(os.path.join(ROOT, 'docs', 'design', 'tokens.json'), encoding='utf-8') as f:
        tokens = {t['name']: t['value'] for t in json.load(f)['color']['tokens']}
    light, dark = (' '.join(f'--{n}: {tokens[n][mode]};' for n in USED) for mode in ('light', 'dark'))
    return f'svg {{ {light} }}\n@media (prefers-color-scheme: dark) {{ svg {{ {dark} }} }}\n'


def esc(s):
    return str(s).replace('&', '&amp;').replace('<', '&lt;').replace('>', '&gt;')


def num(v):
    return f'{v:.1f}'.rstrip('0').rstrip('.')


class Fig:
    def __init__(self, slug, title, desc, height, width=760):
        self.slug, self.title, self.desc = slug, title, desc
        self.w, self.h, self.parts = width, height, []

    def rect(self, x, y, w, h, cls='box', r=6, tip=None):
        shape = f'<rect class="{cls}" x="{num(x)}" y="{num(y)}" width="{num(w)}" height="{num(h)}" rx="{num(r)}"'
        self.parts.append(shape + (f'><title>{esc(tip)}</title></rect>' if tip else '/>'))

    def text(self, x, y, s, cls='s'):
        self.parts.append(f'<text class="{cls}" x="{num(x)}" y="{num(y)}">{esc(s)}</text>')

    def box(self, x, y, w, h, name, *lines, cls='box'):
        """A box with its name and lines under it, centred."""
        self.rect(x, y, w, h, cls)
        top = y + h / 2 - (len(lines) * 16) / 2 + 5
        self.text(x + w / 2, top, name, 'n c')
        for i, line in enumerate(lines):
            self.text(x + w / 2, top + 18 + 16 * i, line, 's c')

    def path(self, points, cls='line', head=True):
        """A line through the points, its right-angled corners rounded, with an arrow head."""
        d = f'M{num(points[0][0])} {num(points[0][1])}'
        for i, (x, y) in enumerate(points[1:], 1):
            if i == len(points) - 1:
                d += f' L{num(x)} {num(y)}'
                break
            (ax, ay), (bx, by) = points[i - 1], points[i + 1]
            r = min(8, math.dist((ax, ay), (x, y)) / 2, math.dist((bx, by), (x, y)) / 2)
            ux, uy = _toward((x, y), (ax, ay), r)
            vx, vy = _toward((x, y), (bx, by), r)
            d += f' L{num(ux)} {num(uy)} Q{num(x)} {num(y)} {num(vx)} {num(vy)}'
        mark = f' marker-end="url(#{self.slug}-head)"' if head else ''
        self.parts.append(f'<path class="{cls}" d="{d}"{mark}/>')

    def svg(self):
        s = self.slug
        head = (f'<defs><marker id="{s}-head" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="8" markerHeight="8" '
                f'markerUnits="userSpaceOnUse" orient="auto"><path class="head" d="M0 0 L8 4 L0 8 Z"/></marker></defs>')
        return '\n'.join([
            f'<svg xmlns="http://www.w3.org/2000/svg" class="dg" viewBox="0 0 {self.w} {self.h}" width="{self.w}" '
            f'height="{self.h}" role="img" aria-labelledby="{s}-title {s}-desc">',
            f'<title id="{s}-title">{esc(self.title)}</title>',
            f'<desc id="{s}-desc">{esc(self.desc)}</desc>',
            f'<style>\n{variables()}{CSS}</style>',
            *([head] if any('marker-end' in p for p in self.parts) else []),
            f'<rect class="paper" width="{self.w}" height="{self.h}"/>',
            *self.parts,
            '</svg>',
        ]) + '\n'


def _toward(a, b, r):
    d = math.dist(a, b)
    return a[0] + (b[0] - a[0]) * r / d, a[1] + (b[1] - a[1]) * r / d


# --- How the parts fit together ----------------------------------------------------------------

def fig_overview():
    f = Fig('overview', 'From the disk to the screen',
            'The first walk fills a first index and a watcher feeds a writer; both make snapshots, which every '
            'search reads, and the writer also keeps the saved index.', 384)
    x, w, h = (24, 212, 400, 588), 148, 80
    top, mid, low = 24, 144, 280
    f.path([(172, top + 40), (212, top + 40)])
    f.path([(172, mid + 40), (212, mid + 40)])
    f.path([(360, top + 40), (400, top + 40)])
    f.path([(360, mid + 40), (400, mid + 40)])
    f.path([(548, top + 40), (588, top + 40)])
    f.path([(548, mid + 40), (588, mid + 40)])
    f.path([(474, mid + h), (474, 252), (286, 252), (286, low)])
    f.path([(662, mid + h), (662, low)])
    f.path([(588, low + 40), (548, low + 40)])
    f.box(x[0], top, w, mid + h - top, 'Disk or share', 'files and folders')
    f.box(x[1], top, w, h, 'First walk', 'lists every folder', 'once')
    f.box(x[1], mid, w, h, 'Watcher', 'says which folders', 'to list again')
    f.box(x[2], top, w, h, 'First index', 'sorted chunks,', 'merged at the end')
    f.box(x[2], mid, w, h, 'Writer', 'one thread, a batch', 'every 50 ms at most')
    f.box(x[3], top, w, mid + h - top, 'Snapshot', 'one state of the', 'index, never changed', cls='key')
    f.box(x[1], low, w, h, 'Saved index', 'a log of batches,', 'read at the next start')
    f.box(x[2], low, w, h, 'Programs', 'window, terminal,', 'command line, phone')
    f.box(x[3], low, w, h, 'Search', 'one snapshot from', 'start to end')
    return f


def fig_snapshot():
    f = Fig('snapshot', 'What a snapshot holds',
            'A base of names, segments of rows and the order map, and beside it the changes since the base was made: '
            'new rows, deleted rows, new names and exact counts.', 372)
    f.rect(16, 16, 520, 340)
    f.text(32, 42, 'Base', 'n')
    f.text(74, 42, 'made by the first walk, then renewed a few segments at a time')
    f.rect(32, 60, 488, 76, 'in')
    f.text(48, 86, 'Names', 'h')
    f.text(48, 106, 'each distinct name once, sorted, so its number is its rank')
    f.text(48, 124, 'signatures, counts of short pieces, extensions')
    for i in range(4):
        x = 32 + i * 124
        f.rect(x, 152, 116, 128, 'in')
        f.text(x + 58, 176, f'Segment {i + 1}', 'h c')
        if i == 0:
            for j, s in enumerate(('folders', 'name, size, time', 'name to rows')):
                f.rect(x + 8, 188 + j * 29, 100, 24, 'cell', 4)
                f.text(x + 58, 204 + j * 29, s, 's c')
        else:
            f.text(x + 58, 220, 'about 1 million', 's c')
            f.text(x + 58, 236, 'rows', 's c')
    f.rect(32, 296, 488, 44, 'in')
    f.text(48, 323, 'Order map', 'h')
    f.text(122, 323, 'the order in which stretches of folders come')
    f.rect(552, 16, 192, 340, 'key')
    f.text(568, 42, 'Changes since', 'n')
    for i, (a, b) in enumerate((('New rows', 'small sorted runs'), ('Deleted rows', 'a bit for each'),
                                ('New names', 'a short list, read whole'), ('Counts', 'exact after every batch'))):
        f.rect(568, 60 + i * 72, 160, 60, 'in')
        f.text(580, 86 + i * 72, a, 'h')
        f.text(580, 105 + i * 72, b)
    return f


def fig_publish():
    f = Fig('publish', 'A search keeps the snapshot it began with',
            'Three snapshots over time. A search that began on snapshot 1 keeps it alive after snapshots 2 and 3 have '
            'replaced it; when that search ends, snapshot 1 is let go.', 264)
    lanes = [(1, 128, 296, 520, 'Search A', 208, 520), (2, 296, 464, 464, 'Search B', 328, 424),
             (3, 464, 728, 728, 'Search C', 544, 664)]
    for x in (296, 464):
        f.path([(x, 24), (x, 208)], 'grid', head=False)
        f.text(x, 232, 'published', 's c')
    for i, (n, start, replaced, freed, name, a, b) in enumerate(lanes):
        y = 28 + i * 60
        f.text(16, y + 22, f'Snapshot {n}', 'h')
        if freed > replaced:
            f.rect(replaced, y, freed - replaced, 36, 'group', 4)
            f.text(freed + 12, y + 22, 'let go when search A ends')
        f.rect(start, y, replaced - start, 36, 'cell', 4)
        f.rect(a, y + 8, b - a, 20, 'fill', 4)
        f.text((a + b) / 2, y + 22, name, 's c on')
    f.rect(128, 246, 14, 10, 'cell', 2)
    f.text(148, 255, 'the current one')
    f.rect(260, 246, 14, 10, 'group', 2)
    f.text(280, 255, 'replaced, still being read')
    return f


# --- Algorithms --------------------------------------------------------------------------------

def fig_windows():
    grams = ('con', 'onf', 'nfi', 'fig', 'conf', 'onfi', 'nfig')
    rows = ('1101011010110101', '0101011010010100', '0111011010010110', '1101010010110100',
            '0101001010010100', '0101010000010100', '0101000010010100')
    f = Fig('windows', 'Which stretches of names can hold “config”',
            'One row of bits for each three- and four-letter piece of the word, one column for each 4 KiB of names. '
            'Only the columns set in every row are read: 4 of 16.', 320)
    x0, step = 96, 40
    f.text(x0, 24, '16 stretches of the sorted names, 4 KiB each')
    both = [all(r[i] == '1' for r in rows) for i in range(16)]
    for j, (gram, row) in enumerate(zip(grams, rows)):
        y = 40 + j * 28
        f.text(80, y + 16, gram, 'mk e')
        for i, bit in enumerate(row):
            f.rect(x0 + i * step, y, 32, 20, 'dim' if bit == '1' else 'cell', 3)
    y = 40 + len(grams) * 28 + 16
    f.path([(16, y - 6), (736, y - 6)], 'grid', head=False)
    f.text(80, y + 24, 'all of them', 'h e')
    for i, on in enumerate(both):
        f.rect(x0 + i * step, y + 6, 32, 28, 'fill' if on else 'cell', 3)
        if on:
            f.text(x0 + i * step + 16, y + 25, 'read', 's c on')
    f.text(x0, y + 60, f'The other {16 - sum(both)} are skipped without a look at their names.')
    return f


def fig_carry():
    text = 'app.conf\0confirm.conf\0icon.svg\0\0'
    word = 'con'
    n = len(text)
    m = sum(1 << i for i in range(n) if text.startswith(word, i))
    s = sum(1 << i for i, c in enumerate(text) if c == '\0')
    full = (1 << n) - 1
    hit = (((~s & full) + m) & s) & full
    f = Fig('carry', 'Each matching name found once, by one addition',
            'The names app.conf, confirm.conf and icon.svg searched for “con”. The match starts are added to the letters '
            'of the names, and the carry stops at the end of each name that matched.', 268)
    x0, step = 92, 20
    label = (('names', 40), ('m', 84), ('s', 128), ('found', 200))
    for name, y in label:
        f.text(76, y + 15, name, ('h' if len(name) > 1 else 'mk') + ' e')
    for i, c in enumerate(text):
        x = x0 + i * step
        end = c == '\0'
        f.text(x + 9, 55, '·' if end else c, 'mk c')
        for bits, y in ((m, 84), (s, 128), (hit, 200)):
            on = bits >> i & 1
            cls = ('fill' if bits == hit else 'dim') if on else 'cell'
            f.rect(x, y, 18, 20, cls, 3)
            f.text(x + 9, y + 15, on, 'm c on' if on and bits == hit else 'm c' if not on else 'm c inv')
    i = 0
    while i < n:  # the carry, from a name's first match to the name's end
        if m >> i & 1:
            end = text.index('\0', i)
            f.path([(x0 + i * step + 9, 174), (x0 + end * step + 5, 174)], 'lead')
            i = end
        i += 1
    f.text(76, 179, 'carry', 'h e')
    f.text(x0, 24, '“con” in 32 bytes of names: a match starts at each 1 of m, a name ends at each 1 of s')
    f.text(x0, 248, 'found = ((not s) + m) and s. confirm.conf holds “con” twice and is found once.')
    return f


def fig_ways():
    f = Fig('ways', 'Two ways from names to rows',
            'Left: walk the rows of a folder in order and test each one. Right: take each matching name and follow its '
            'list to the rows that carry it.', 332)
    hits = {3, 9, 10, 17, 22, 28, 31, 37}
    for x, name, line in ((16, 'Walk the rows', 'in order, testing each one'),
                          (392, 'Follow the lists', 'from each matching name to its rows')):
        f.rect(x, 16, 352, 300)
        f.text(x + 20, 44, name, 'n')
        f.text(x + 20, 64, line)

    def cells(x0, read):
        for i in range(40):
            x, y = x0 + (i % 8) * 24, 88 + (i // 8) * 24
            f.rect(x, y, 20, 20, 'fill' if i in hits else 'dim' if read else 'cell', 3)
    cells(36, True)
    f.path([(240, 98), (240, 202)])
    f.text(252, 142, 'every row is')
    f.text(252, 158, 'looked at')
    for i, name in enumerate(('config', 'configure', 'reconfig')):
        y = 96 + i * 40
        f.rect(412, y, 84, 26, 'in', 4)
        f.text(454, y + 17, name, 'mk c')
        f.path([(496, y + 13), (524, y + 13)])
    cells(532, False)
    for x, a, b in ((36, 'Best when many rows match, or the folder', 'is small: it stops once the screen is full.'),
                    (412, 'Best when few names match in a large', 'index: the other rows are never read.')):
        f.text(x, 248, a)
        f.text(x, 266, b)
    f.rect(36, 286, 14, 14, 'fill', 3)
    f.text(56, 298, 'matches')
    f.rect(124, 286, 14, 14, 'dim', 3)
    f.text(144, 298, 'read')
    f.rect(412, 286, 14, 14, 'cell', 3)
    f.text(432, 298, 'not read')
    return f


def fig_move():
    f = Fig('move', 'Moving a folder edits the order map, not the rows',
            'The rows of 10,000 folders stay where they are. Before the move the order map is one piece; after the folder '
            'Photos moves to a later place it is four pieces, in the new order.', 316)
    x0, w = 24, 712
    at = lambda v: x0 + w * v / 10000

    def strip(y, h, pieces, cls='cell'):
        x = x0
        for a, b, name, own in pieces:
            width = w * (b - a) / 10000
            f.rect(x, y, width - 3, h, own or cls, 4)
            f.text(x + (width - 3) / 2, y + h / 2 + 4, name, 's c on' if own == 'fill' else 's c')
            x += width
    f.text(x0, 28, 'The rows, as they are stored', 'h')
    f.text(x0 + 184, 28, 'nothing here changes')
    strip(40, 40, [(0, 3000, 'folders 0 to 2,999', None), (3000, 4500, 'Photos', 'fill'),
                   (4500, 8000, 'folders 4,500 to 7,999', None), (8000, 10000, '8,000 to 9,999', None)])
    f.text(x0, 124, 'Order map before', 'h')
    strip(136, 32, [(0, 10000, 'one piece: 0 to 9,999', 'in')])
    f.text(x0, 212, 'Order map after Photos moved', 'h')
    x = 0
    pieces = [(0, 3000, '0 to 2,999', 'in'), (4500, 8000, '4,500 to 7,999', 'in'),
              (3000, 4500, 'Photos', 'fill'), (8000, 10000, '8,000 to 9,999', 'in')]
    strip(224, 32, pieces)
    f.text(x0, 288, 'Four pieces to write, whether Photos holds ten files or a million. The next merge makes one piece of them again.')
    return f


def fig_first_index():
    f = Fig('first-index', 'How the first index is built',
            'Entries go into sorted chunks as the walk finds them, and one pass merges the chunks into the base. '
            'Searches work earlier, on partial snapshots made at 65,536 entries and every four times as many.', 348)
    f.path([(148, 108), (184, 108)])
    for y in (52, 108, 164):
        f.path([(356, y), (392, y)] if y == 108 else [(356, y), (374, y), (374, 96 if y < 108 else 120), (392, 96 if y < 108 else 120)])
    f.path([(540, 108), (588, 108)])
    f.box(16, 68, 132, 80, 'Walk', 'entries in the', 'order it lists them')
    for i, y in enumerate((32, 88, 144)):
        f.box(188, y, 168, 40, f'Chunk {i + 1}', cls='box')
    f.text(272, 204, 'a million entries each,', 's c')
    f.text(272, 220, 'their names sorted', 's c')
    f.box(396, 68, 144, 80, 'Merge', 'one pass, always the', 'least name left', cls='key')
    f.box(592, 68, 152, 80, 'Base', 'the same bytes as', 'sorting it all at once')
    f.path([(24, 296), (736, 296)], 'line')
    for x, a in ((88, '65,536'), (232, '262,144'), (376, '1 million'), (520, '4 million'), (664, '17 million')):
        f.parts.append(f'<circle class="fill ring" cx="{x}" cy="296" r="6"/>')
        f.text(x, 322, a, 's c')
    f.text(24, 268, 'Searchable while it runs: a partial snapshot after', 'h')
    f.text(736, 268, 'entries found', 's e')
    return f


def fig_tiny():
    f = Fig('tiny', 'A search in the Tiny layout reads a few pages',
            'The index is one file read 4 KiB at a time. A word goes through the gram directory to the pages of names that '
            'can hold it, then through each name’s list to its rows.', 276)
    steps = (('Pieces of names', 'which pages of names', 'hold “lib”, “ibst”, …'), ('Names', 'read those pages, test', 'each name on them'),
             ('Lists', 'the rows of each name', 'that matched'), ('Rows', 'the page of each row', 'on the screen'))
    for i, (name, a, b) in enumerate(steps):
        x = 16 + i * 188
        f.box(x, 56, 164, 84, name, a, b, cls='box')
        if i:
            f.path([(x - 24, 98), (x, 98)])
    f.text(16, 32, 'One file, nothing but its outline kept in memory', 'h')
    f.text(16, 176, 'Also in the file, so that other orders can stop early', 'h')
    for i, (name, a) in enumerate((('Rows by size, by date', 'for a sorted list or a filter such as size:>1gb'),
                                   ('Names again, in folder order', 'for common words, read until the screen is full'))):
        x = 16 + i * 376
        f.rect(x, 192, 352, 64, 'in')
        f.text(x + 16, 218, name, 'h')
        f.text(x + 16, 238, a)
    return f


# --- Results -----------------------------------------------------------------------------------

def results():
    with open(os.path.join(ROOT, 'docs', 'perf', 'results.json'), encoding='utf-8') as f:
        return json.load(f)


def bars(f, rows, y, x0, width, top, step, unit, height=16):
    """Bars from a zero line at x0: each row a label and one or two values, the second one's bar
    (grey) under the first's. `width` pixels stand for `top`."""
    for i, (label, *values) in enumerate(rows):
        at = y + i * step
        f.text(x0 - 12, at + step / 2 - 1, label, 'h e')
        for j, v in enumerate(values):
            w = max(2, width * v / top)
            by = at + (step - 8 - height * len(values) - 2 * (len(values) - 1)) / 2 + j * (height + 2)
            f.rect(x0, by, w, height, 'dim' if j else 'fill', min(3, w / 2), f'{label}: {v:g} {unit}')
            f.text(x0 + w + 8, by + height - 4, f'{v:g} {unit}')


def fig_search_times():
    rows = results()['first_rows_ms_at_20m']
    f = Fig('search-times', 'Time to the first rows, 20 million entries',
            'Searches by name take under 1 ms; the slowest, everything sorted by size, takes 24.1 ms, over the 16.7 ms '
            'of one frame.', 60 + len(rows) * 32 + 12)
    x0, width, top = 200, 460, 25
    frame = x0 + width * 16.7 / top
    f.text(frame, 20, 'one frame at 60 Hz, 16.7 ms', 's c')
    f.path([(frame, 30), (frame, f.h - 12)], 'group', head=False)
    f.path([(x0, 40), (x0, f.h - 12)], 'grid', head=False)
    bars(f, rows, 48, x0, width, top, 32, 'ms')
    return f


def paired(slug, title, desc, rows, names, top, unit):
    f = Fig(slug, title, desc, 48 + len(rows) * 52)
    x0 = 200
    for x, cls, name in ((x0, 'fill', names[0]), (x0 + 200, 'dim', names[1])):
        f.rect(x, 12, 14, 14, cls, 3)
        f.text(x + 20, 24, name)
    f.path([(x0, 36), (x0, f.h - 8)], 'grid', head=False)
    bars(f, rows, 40, x0, 460, top, 52, unit)
    return f


def fig_shortcuts():
    return paired('shortcuts', 'What the shortcuts are worth, 2.3 million entries',
                  'With every shortcut switched off, the first 50 rows take 87 to 227 ms; with them, 0.002 to 5.1 ms.',
                  results()['shortcuts_ms_at_2m'], ('as shipped', 'every shortcut off'), 240, 'ms')


def fig_memory():
    rows = [(name, packed, full) for name, full, packed in results()['memory_mb_at_20m']]
    return paired('memory', 'What the index holds in memory, 20 million entries',
                  'Names take the most, 254 MB in both layouts. The Packed layout saves on the lists, the folders and '
                  'the names of rows.', rows, ('Packed layout', 'Full layout'), 270, 'MB')


FIGURES = [v for k, v in list(globals().items()) if k.startswith('fig_')]


def stale():
    """The drawings whose file is missing or differs from what this would write."""
    out = []
    for make in FIGURES:
        fig = make()
        path = os.path.join(OUT, fig.slug + '.svg')
        if not os.path.exists(path):
            out.append(fig.slug)
            continue
        with open(path, encoding='utf-8') as f:
            if f.read() != fig.svg():
                out.append(fig.slug)
    return out


def main():
    differ = stale()
    if '--check' in sys.argv[1:]:
        print('differ: ' + (', '.join(differ) or 'none'))
        return 1 if differ else 0
    os.makedirs(OUT, exist_ok=True)
    for make in FIGURES:
        fig = make()
        if fig.slug in differ:
            with open(os.path.join(OUT, fig.slug + '.svg'), 'w', encoding='utf-8', newline='\n') as f:
                f.write(fig.svg())
    print('wrote: ' + (', '.join(differ) or 'none, all up to date'))
    return 0


if __name__ == '__main__':
    sys.exit(main())
