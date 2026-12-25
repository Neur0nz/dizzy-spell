"""Check that index-core's modules keep to the layers of the planned crate split.

Usage, from the repository root:
    python scripts/layers.py          # exit 1 and list every edge that points up a layer
    python scripts/layers.py --graph  # also print each module's layer and what it uses

index-core is to become five crates under a facade. A crate can only use the crates below it, so before any file moves, every
`crate::<module>` path in a module must name a module of its own layer or one it may use. The
layers already split out (CRATES) must live in their own crate, and the rest in index-core,
whose lib.rs re-exports the split crates' modules under their old names. This
checks library code and its unit tests alike, since a unit test moves with its module and cannot
reach a crate above. lib.rs, the facade's re-exports, is not checked itself; a path through one
of them (`crate::FirstIndex`) counts as a use of the module it re-exports (`first`).

A module that is in no layer is an error: put a new module in LAYERS when you add it.
"""

import os
import re
import sys

SRC = 'crates/index-core/src'
# Layers that are crates of their own already, and where their sources are. Every other layer
# is still in index-core (SRC).
CRATES = {
    'cell': 'crates/index-cell/src',
    'names': 'crates/index-names/src',
}
# The crate names index-core uses those layers' modules by.
CRATE_PATHS = {'index_cell', 'index_names'}

# Layer -> its modules. Each layer is a crate-to-be.
LAYERS = {
    'cell': ['cell'],
    'names': ['attr', 'budget', 'check_names', 'chunks', 'compress', 'counts', 'dict', 'error',
              'ext', 'fold', 'fold_table', 'fuzzy', 'needle', 'pages', 'par', 'phases', 'scan',
              'search', 'side', 'signature', 'vector'],
    'base': ['base', 'check_base', 'classes', 'column', 'delta', 'device', 'hash', 'keep_free',
             'listed', 'packed', 'paged', 'pager', 'postings', 'spill', 'source',
             'tree', 'view', 'within'],
    'rows': ['base_query', 'merge', 'rows', 'sizes', 'snapshot', 'space', 'target', 'validate', 'writer'],
    'store': ['first', 'store', 'thread', 'tiny'],
}
# Layer -> the layers it may use besides itself.
USES = {
    'cell': set(),
    'names': set(),
    'base': {'names'},
    'rows': {'names', 'base'},
    'store': {'cell', 'names', 'base', 'rows'},
}

# Edges allowed for now, each with the phase that removes it: (module, module it uses).
ALLOWED = {
    # merge::tests::same_base compares two bases by their saved bytes (store::parts), which is
    # what the merge oracles promise. Phase 3 (the store crate) moves those oracles, or the
    # comparison, into the store crate.
    ('merge', 'store'),
}

LAYER = {m: layer for layer, mods in LAYERS.items() for m in mods}


def module_of(path, src):
    """The top-level module of a source file; a split crate that is one file is its layer's only
    module (index-cell's lib.rs is `cell`)."""
    rel = os.path.relpath(path, src).replace(os.sep, '/')
    if rel == 'lib.rs':
        return None
    return rel.split('/')[0].removesuffix('.rs')


def strip_comments(text):
    text = re.sub(r'/\*.*?\*/', '', text, flags=re.S)
    return re.sub(r'//[^\n]*', '', text)


def group_items(body):
    """The first path segment of each item of a `{...}` use group."""
    out, depth, cur = [], 0, ''
    for ch in body + ',':
        if ch == ',' and depth == 0:
            name = re.match(r'\s*([A-Za-z_][A-Za-z_0-9]*)', cur)
            if name:
                out.append(name.group(1))
            cur = ''
            continue
        depth += ch == '{'
        depth -= ch == '}'
        cur += ch
    return out


def used_modules(text):
    """(module, line) for every `crate::module` path, `crate::{a, b::c}` groups included."""
    for m in re.finditer(r'\b(?:crate|index_names|index_cell)::(\{|[A-Za-z_][A-Za-z_0-9]*)', text):
        line = text.count('\n', 0, m.start()) + 1
        if m.group(1) != '{':
            yield m.group(1), line
            continue
        i = j = m.end()
        depth = 1
        while depth:
            depth += text[j] == '{'
            depth -= text[j] == '}'
            j += 1
        for name in group_items(text[i:j - 1]):
            yield name, line


def reexports():
    """Item -> module, for each `pub use <module>::...` of lib.rs."""
    with open(os.path.join(SRC, 'lib.rs'), encoding='utf-8') as fh:
        text = strip_comments(fh.read())
    out = {}
    for m in re.finditer(r'\bpub use ([a-z_][a-z_0-9]*)::(\{[^}]*\}|[A-Za-z_][A-Za-z_0-9]*)', text):
        names = group_items(m.group(2)[1:-1]) if m.group(2).startswith('{') else [m.group(2)]
        for name in names:
            # `pub use index_names::fuzzy` re-exports a module of a split crate by its own name.
            out[name] = name if m.group(1) in CRATE_PATHS else m.group(1)
    return out


def sources():
    """(path, its crate's src, the crate's layer or None for index-core) for every source."""
    for src, layer in [(SRC, None)] + [(d, l) for l, d in CRATES.items()]:
        for root, _, files in os.walk(src):
            for f in sorted(files):
                if f.endswith('.rs'):
                    yield os.path.join(root, f), src, layer


def main():
    graph = '--graph' in sys.argv[1:]
    errors, uses = [], {}
    via_lib = reexports()
    for path, src, crate_layer in sources():
        mod = module_of(path, src)
        if mod is None:
            if crate_layer is None or len(LAYERS[crate_layer]) > 1:
                continue  # a crate root of re-exports and module declarations
            mod = LAYERS[crate_layer][0]
        if mod not in LAYER:
            errors.append(f'{path}: module `{mod}` is in no layer of scripts/layers.py')
            continue
        home = CRATES.get(LAYER[mod], SRC)
        if home != src:
            errors.append(f'{path}: module `{mod}` belongs in {home}, the {LAYER[mod]} layer')
        with open(path, encoding='utf-8') as fh:
            text = strip_comments(fh.read())
        for used, line in used_modules(text):
            used = via_lib.get(used, used)
            if used == mod or used not in LAYER:
                continue  # itself, or not a module (a macro, a constant of lib.rs)
            uses.setdefault(mod, set()).add(used)
            a, b = LAYER[mod], LAYER[used]
            if a != b and b not in USES[a] and (mod, used) not in ALLOWED:
                errors.append(f'{path}:{line}: `{mod}` ({a}) uses `{used}` ({b}), '
                              f'which {a} may not use')
    if graph:
        for layer, mods in LAYERS.items():
            for m in mods:
                print(f'{layer:6} {m:12} -> {" ".join(sorted(uses.get(m, ())))}')
    for e in errors:
        print(e)
    if errors:
        print(f'{len(errors)} edge(s) break the layers', file=sys.stderr)
        return 1
    print('index-core keeps to its layers')
    return 0


if __name__ == '__main__':
    sys.exit(main())
