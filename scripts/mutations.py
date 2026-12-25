"""Apply each mutation below alone, run the tests, record whether they caught it, restore.

Usage, from the repository root:
    python scripts/mutations.py [number ...]    # all of them, or those named
    python scripts/mutations.py --check         # only that each text is found exactly once

Each mutation replaces one exact piece of source text. The tests of index-core and of the crate
the text is in run optimized (profile `gate`), so that the property tests finish in reasonable
time; they validate every snapshot themselves. Mutations of the publishing cell also run its
small loom model. A mutation is caught when any test fails. The file is restored from memory
afterwards whatever happens, and the script checks that the tree is clean.

It exits 1 when a mutation survived or did not compile, and before any test when a text is not
found exactly once: the code it breaks has changed, so write the same break for the new code.
"""

import glob
import os
import re
import subprocess
import sys

TESTS = ['cargo', 'test', '--profile', 'gate', '--no-fail-fast', '-p', 'index-core']
LOOM = ['cargo', 'test', '--profile', 'gate', '-p', 'index-cell', '--lib',
        'loom_tests::one_reader_one_pin_two_publishes']
TIMEOUT = 1800
# Where proptest saves the seeds of failures: beside an integration test, and by the source file
# of a unit test.
SEEDS = ['crates/*/tests/*.proptest-regressions', 'crates/*/proptest-regressions/**/*.txt']

# (number, spec section, description, file under crates/, old text, new text, also run loom)
MUTATIONS = [
    (1, 1, 'The end of a stretch found one place early', 'index-core/src/base/layout.rs',
     '        Some((s, hi))\n    }', '        Some((s, hi - 1))\n    }', False),
    (2, 1, 'The end of a stretch found one place late', 'index-core/src/base/layout.rs',
     '        Some((s, hi))\n    }', '        Some((s, hi + 1))\n    }', False),
    (3, 1, 'A destination chosen by exact bytes instead of dictionary order', 'index-core/src/writer.rs',
     'let after = |n: u32| cmp_folded(&self.work.name(n), name) == Ordering::Greater;',
     'let after = |n: u32| &*self.work.name(n) > name;', False),
    (4, 1, 'A tie-break comparing row numbers instead of places', 'index-core/src/rows/exec.rs',
     'None => (((sp.g + (r - sp.a)) as u128) << 32 | 0xFFFF_FFFF) << 64,',
     'None => ((r as u128) << 32 | 0xFFFF_FFFF) << 64,', False),
    (5, 1, 'A new folder placed before its previous sibling instead of after its whole subtree',
     'index-core/src/writer.rs', 'best.unwrap_or_else(|| self.stretch(parent).1)',
     'best.unwrap_or_else(|| self.stretch(parent).0 + 1)', False),
    (6, 1, 'A deletion that leaves a piece behind', 'index-core/src/writer.rs',
     '        self.work.tree.order.cut(s, e, &rows);\n    }',
     '        self.work.tree.order.cut(s + 1, e, &rows);\n    }', False),
    (7, 3, 'A lookup that skips the pending table', 'index-core/src/writer.rs',
     'if let Some(p) = self.pending.get(&(parent, id)) {',
     'if let Some(p) = None::<&Pending> {', False),
    (8, 3, 'A replaced row whose dead bit is not set', 'index-core/src/writer.rs',
     'Some(at) => self.kill(parent, id, at),', 'Some(_) => {}', False),
    (9, 3, 'A count applied per change instead of net: a put that overwrites a pending row '
           'counts again', 'index-core/src/writer.rs',
     'Some(Loc::Pending) => {}', 'Some(Loc::Pending) => self.count(id, 1),', False),
    (10, 3, 'A removal that marks base rows dead and misses the run rows under the same folders',
     'index-core/src/writer.rs', '                    if dead.set(r) {\n                        gone.push(run.name',
     '                    if false && dead.set(r) {\n                        gone.push(run.name',
     False),
    (11, 3, 'A pin that does not read the pointer a second time', 'index-cell/src/lib.rs',
     'let again = cell.current.load(SeqCst);', 'let again = p;', True),
    (12, 3, 'A publish that lets go of a snapshot named by a slot', 'index-cell/src/lib.rs',
     'if named.contains(&r) {', 'if false && named.contains(&r) {', True),
    (13, 4, 'A range total that does not subtract its dead rows', 'index-core/src/rows/plan.rs',
     'Some(d) if opt.dead_counts => n - d.count_in(sp.a, sp.b) as u64,',
     'Some(_) if opt.dead_counts => n,', False),
    (14, 4, 'The count tables count names with no living entry', 'index-core/src/delta.rs',
     'let names = (w > 0) as i64 - (old > 0) as i64;', 'let names = 0i64;', False),
    (15, 4, 'A run row placed after the base row it should precede', 'index-core/src/rows/runs.rs',
     'piece_g + (a + slot - piece_row) as u64',
     'piece_g + (a + slot + 1 - piece_row) as u64', False),
    (16, 4, "A run's rows for a name taken without the scope test", 'index-core/src/rows/runs.rs',
     '                    let keyed_in_scope = self',
     '                    let keyed_in_scope = true || self', False),
    (17, 4, 'Per-chunk dead counts that miss the chunks between the two ends', 'index-names/src/chunks.rs',
     '            n += self.chunks[c as usize].as_ref().map_or(0, |c| c.count);',
     '            n += 0;', False),
    (18, 1, 'A piece split without recomputing the rows of its parts', 'index-core/src/tree.rs',
     'let rows = if len == p.len { p.rows } else { rows(pos, len) };',
     'let rows = p.rows;', False),
    # Mutations 3 and 5 again, in the table that places a batch's new folders under one parent
    # (the release build has no debug check comparing it with the search of one folder).
    (19, 1, 'A destination chosen by exact bytes, when placing a batch of new folders',
     'index-core/src/writer.rs', 'cmp_folded(&self.work.name(n), name) != Ordering::Greater);',
     '&*self.work.name(n) <= name);', False),
    (20, 1, 'A new folder placed before its previous sibling, when placing a batch',
     'index-core/src/writer.rs', '(v, self.stretch(parent).1)', '(v, self.stretch(parent).0 + 1)', False),
    # The lazy merge of run rows into a walk in tree order.
    (21, 4, 'Runs merged within a piece by folder alone, ignoring the name', 'index-core/src/rows/runs.rs',
     'let key = (run.parent[i], exec.view.rank(run.name[i]));',
     'let key = (run.parent[i], 0u64);', False),
    (22, 4, 'A piece opened only once the walk has passed its first base row', 'index-core/src/rows/runs.rs',
     '(((p.piece_g as u128) << 32 | p.place as u128) << 64) < x',
     '((((p.piece_g + 1) as u128) << 32 | p.place as u128) << 64) < x', False),
    (23, 4, 'A merge that opens pieces ahead of the walk', 'index-core/src/rows/runs.rs',
     '        let Some(x) = limit else {\n            return true;\n        };',
     '        let Some(x) = limit else {\n            return true;\n        };\n'
     '        let _ = x;\n        return true;', False),
    # Block headers of runs, for run rows kept by key.
    (24, 2, "A block's time range judged by its sizes", 'index-core/src/rows/runs.rs',
     'narrow(&mut part.ranges, |attr| run.block_range(b, attr))',
     'narrow(&mut part.ranges, |_| run.block_range(b, Attr::Size))', False),
    (25, 2, 'A range test dropped where the header only overlaps the range', 'index-core/src/rows/filter.rs',
     'if lo <= min && max <= hi {', 'if lo <= min || max <= hi {', False),
    (26, 2, "A block's best key taken from the wrong end", 'index-core/src/rows/runs.rs',
     'part.best = self.key(if self.order.descending { max } else { min });',
     'part.best = self.key(if self.order.descending { min } else { max });', False),
    (27, 2, 'A block that only ties the worst key kept passed over', 'index-core/src/rows/runs.rs',
     'sink.bound().is_some_and(|bound| p.best > bound)',
     'sink.bound().is_some_and(|bound| p.best >= bound)', False),
    (28, 2, 'Blocks not taken best first, though the first one out of reach ends the rest',
     'index-core/src/rows/runs.rs', 'parts.sort_by_key(|p| p.best);', 'let _ = &mut parts;', False),
    (29, 2, "A block's header not built from its own rows", 'index-core/src/delta.rs',
     '            .map(|(s, m)| RunBlock::of(s, m))\n            .collect();\n        for col',
     '            .map(|(s, m)| RunBlock::of(m, s))\n            .collect();\n        for col', False),
]


def seed_files():
    return [f for pattern in SEEDS for f in glob.glob(pattern, recursive=True)]


def failed_tests(output):
    return sum(int(m) for m in re.findall(r'(\d+) failed', output))


def run(cmd, env=None):
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=TIMEOUT, env=env)
        return r.returncode, r.stdout + r.stderr
    except subprocess.TimeoutExpired as e:
        return 'timeout', (e.stdout or b'').decode(errors='replace')


def misplaced(mutations):
    """A line for each mutation whose text is not in its file exactly once."""
    out = []
    for (n, _, what, file, old, _, _) in mutations:
        path = 'crates/' + file
        found = open(path, encoding='utf-8').read().count(old) if os.path.exists(path) else None
        if found != 1:
            out.append('%d (%s): %s' % (n, what, path + ' is missing' if found is None
                                        else 'text found %d times in %s' % (found, path)))
    return out


def main(args):
    check = args == ['--check']
    wanted = set() if check else {int(a) for a in args}
    mutations = [m for m in MUTATIONS if not wanted or m[0] in wanted]
    lost = misplaced(mutations)
    if check or lost:
        print('\n'.join(lost) or '%d mutations, each text found once' % len(mutations))
        return 1 if lost else 0
    results = []
    missed = 0
    for (n, section, what, file, old, new, loom) in mutations:
        path = 'crates/' + file
        original = open(path, encoding='utf-8').read()
        # Property tests save the seeds of their failures; a mutant's seeds are not kept.
        seeds = {f: open(f, encoding='utf-8').read() for f in seed_files()}
        try:
            open(path, 'w', encoding='utf-8', newline='\n').write(original.replace(old, new))
            code, out = run(TESTS + ['-p', file.split('/')[0]])
            caught = code != 0
            detail = 'timeout' if code == 'timeout' else '%d tests failed' % failed_tests(out)
            if loom:
                env = dict(os.environ, RUSTFLAGS='--cfg loom', CARGO_TARGET_DIR='target/loom')
                lcode, lout = run(LOOM, env)
                out += lout
                detail += '; loom: %s' % ('failed' if lcode != 0 else 'passed')
                caught = caught or lcode != 0
            if 'could not compile' in out:
                caught, verdict = False, 'DOES NOT COMPILE'
            else:
                verdict = ('caught, ' if caught else 'SURVIVED, ') + detail
            missed += not caught
            results.append((n, section, what, file, verdict))
        finally:
            open(path, 'w', encoding='utf-8', newline='\n').write(original)
            for f in seed_files():
                if f in seeds:
                    open(f, 'w', encoding='utf-8', newline='\n').write(seeds[f])
                else:
                    os.remove(f)
        print(results[-1], flush=True)
    status = subprocess.run(['git', 'status', '--porcelain', 'crates'], capture_output=True,
                            text=True).stdout
    print('tree clean afterwards:', status.strip() == '')
    print('| # | Mutation | Spec | File | Result |')
    print('|---|---|---|---|---|')
    for (n, section, what, file, result) in results:
        print('| %d | %s | %d | `%s` | %s |' % (n, what, section, file, result))
    return 1 if missed else 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
