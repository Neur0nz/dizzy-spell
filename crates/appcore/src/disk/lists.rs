//! The lists under the treemap.

use super::*;

/// `folder`'s contents, those of its open folders under each.
pub(super) fn contents(
    tree: &Weighed,
    folder: FolderAt,
    depth: u16,
    open: &HashSet<FolderAt>,
    out: &mut Vec<Line>,
) {
    let of = tree.of(folder);
    let files: HashMap<SpaceFolder, u64> = match (&tree.0.lens, folder.index) {
        (None, Some(i)) => tree.0.space.child_files(i).into_iter().collect(),
        // Those that match are not counted by folder.
        _ => HashMap::new(),
    };
    for k in tree.children(folder) {
        let mut l = line(&k, of);
        l.depth = depth;
        l.files = l.folder.filter(|_| tree.0.lens.is_none()).map(|f| {
            let index = f.index.and_then(|i| files.get(&i)).copied();
            index.unwrap_or(0) + tree.0.beside(f.rest).files
        });
        l.open = l.folder.is_some_and(|f| open.contains(&f));
        out.push(l);
        if let (Some(f), true) = (l.folder, l.open) {
            contents(tree, f, depth + 1, open, out);
        }
    }
}

/// What is still there of what was found, in the folder shown, which holds `of` bytes.
/// Nothing counts twice: what lies in something else that was found goes with that.
pub(super) fn suggestions(state: &State, ask: &Ask, of: u64) -> Vec<Suggestion> {
    let found = &ask.found;
    if state.lens.is_some() {
        return Vec::new();
    }
    let of_rules = found.by_rule.iter().flat_map(|r| &r.1);
    let mut keys: HashSet<PathBuf> = of_rules.map(|p| key(p).into_owned()).collect();
    let copies = found.copies.iter().filter(|c| {
        let size = |p: &Path| Some(state.lookup(p)?.size);
        // The one that stays is not to go as something else.
        let goes = key(&c.other).ancestors().any(|p| keys.contains(p));
        !goes && size(&c.other).is_some() && size(&c.path) == size(&c.other)
    });
    let copies: Vec<PathBuf> = copies.map(|c| c.path.clone()).collect();
    let mut all: Vec<(Rule, &PathBuf)> = Vec::new();
    for (rule, paths) in &found.by_rule {
        all.extend(paths.iter().map(|p| (*rule, p)));
    }
    all.extend(copies.iter().map(|p| (Rule::Copies, p)));
    let mut taken: HashSet<PathBuf> = HashSet::new();
    keys.extend(copies.iter().map(|p| key(p).into_owned()));
    let mut v: Vec<Suggestion> = Vec::new();
    for (rule, path) in all {
        let key = key(path).into_owned();
        let inside = key.ancestors().skip(1).any(|p| keys.contains(p));
        let here = ask.folder.as_os_str().is_empty() || below(path, &ask.folder);
        if inside || !here || !taken.insert(key) {
            continue;
        }
        let Some(k) = state.lookup(path).filter(|k| k.size > 0) else {
            continue;
        };
        let mut l = line(&k, of);
        l.depth = 1;
        l.files = k.folder.map(|f| state.total(f).1);
        match v.iter_mut().find(|s| s.rule == rule) {
            Some(s) => {
                s.bytes += l.size;
                s.items.push(l);
            }
            None => v.push(Suggestion {
                rule,
                bytes: l.size,
                items: vec![l],
            }),
        }
    }
    for s in &mut v {
        s.items.sort_by_key(|l| std::cmp::Reverse(l.size));
    }
    v.sort_by_key(|s| (!s.rule.is_safe(), std::cmp::Reverse(s.bytes)));
    v
}

pub(super) fn tidy_lines(all: &[Suggestion], open: &HashSet<Rule>, of: u64) -> Vec<Line> {
    let mut v = Vec::new();
    for s in all {
        let open = open.contains(&s.rule);
        v.push(Line {
            item: Entry::Rule(s.rule),
            folder: None,
            size: s.bytes,
            online: 0,
            of,
            at_least: s.items.iter().any(|l| l.at_least),
            // How many things, not files.
            files: Some(s.items.len() as u64),
            kind: SpaceKind::Other,
            depth: 0,
            open,
        });
        if open {
            v.extend(&s.items);
        }
    }
    v
}

pub(super) fn line(k: &Child, of: u64) -> Line {
    Line {
        item: k.item,
        folder: k.folder,
        size: k.size,
        online: k.online,
        of,
        at_least: k.at_least,
        files: None,
        kind: k.kind,
        depth: 0,
        open: false,
    }
}

/// The `most` largest files beneath `folder`, the largest first. A folder is at least as
/// large as anything in it, so taking the largest entry met so far, and opening it when it is
/// a folder, meets the files in order and opens only the folders larger than the last of them.
pub(super) fn largest(
    tree: &Weighed,
    folder: FolderAt,
    most: usize,
    stop: &Stop,
) -> Result<Vec<Line>, No> {
    // By size, then the order met, so that the list is the same each time.
    let mut met: Vec<Line> = Vec::new();
    let mut heap: BinaryHeap<(u64, std::cmp::Reverse<usize>)> = BinaryHeap::new();
    let mut out = Vec::new();
    let of = tree.of(folder);
    let mut open = Some(folder);
    loop {
        if stop.stopped() {
            return Err(No::Stopped);
        }
        if let Some(f) = open.take() {
            for k in tree.children(f).iter().filter(|k| {
                // What stands for many is not one of the largest.
                k.size > 0 && !k.item.is_many()
            }) {
                heap.push((k.size, std::cmp::Reverse(met.len())));
                met.push(line(k, of));
            }
        }
        let Some((_, std::cmp::Reverse(i))) = heap.pop() else {
            break;
        };
        match met[i].folder {
            Some(f) => open = Some(f),
            None => out.push(met[i]),
        }
        if out.len() == most {
            break;
        }
    }
    Ok(out)
}

pub(super) fn by_kind(types: &[ExtTotal], beside: &Sums) -> Vec<KindTotal> {
    let mut v = SpaceKind::ALL.map(|kind| KindTotal {
        kind,
        files: 0,
        bytes: 0,
    });
    for t in types {
        let sum = &mut v[kind_index(t.kind)];
        sum.files += t.files;
        sum.bytes += t.bytes;
    }
    // How many files of each kind were measured is not kept.
    v.iter_mut()
        .zip(beside.kinds)
        .for_each(|(k, b)| k.bytes += b);
    let some = |k: &KindTotal| k.files > 0 || k.bytes > 0;
    let mut v: Vec<KindTotal> = v.into_iter().filter(some).collect();
    v.sort_by_key(|k| std::cmp::Reverse(k.bytes));
    v
}
