//! Type-tab counts from tables, so that the type tabs of an empty query or a query of one or
//! two bytes need no pass over the names.
//!
//! Extensions are sorted into the type classes the type tabs show (`CLASSES`, and everything
//! else). For the empty query and for every folded byte and pair of folded bytes, a table holds
//! how many living entries and how many living folders carry a name that contains it, class by
//! class. The files of a class are its entries less its folders.
//!
//! The table over the dictionary is built by `Snapshot::warm`, on the engine's warm-up thread,
//! and again before a dictionary rewrite is published; until then the type tabs are counted by
//! the pass, so a query never waits for it.
//! Changes since are kept per key, from the net change of entries per name and of folders per
//! name of each publish.

use crate::counts::on_threads;
use crate::dict::Dictionary;
use crate::ext::{extension_of, Extensions, NO_EXT};
use crate::fold::fold_byte;
use crate::tree::FolderNames;
use std::sync::{Arc, OnceLock};

/// Extensions of the code tab, lowercase, without the dot.
pub const CODE: &[&[u8]] = &[
    b"rs", b"c", b"h", b"cc", b"cpp", b"cxx", b"hpp", b"hh", b"cs", b"go", b"java", b"kt", b"kts",
    b"scala", b"swift", b"m", b"mm", b"py", b"pyi", b"rb", b"php", b"pl", b"lua", b"js", b"mjs",
    b"cjs", b"jsx", b"ts", b"tsx", b"vue", b"svelte", b"html", b"htm", b"css", b"scss", b"sass",
    b"less", b"sh", b"bash", b"zsh", b"fish", b"ps1", b"psm1", b"bat", b"cmd", b"sql", b"r", b"jl",
    b"hs", b"ml", b"mli", b"fs", b"fsx", b"ex", b"exs", b"erl", b"clj", b"cljs", b"dart", b"zig",
    b"nim", b"v", b"sv", b"vhd", b"asm", b"s", b"toml", b"yaml", b"yml", b"json", b"xml", b"ini",
    b"cfg", b"conf", b"gradle", b"cmake", b"mk", b"proto", b"graphql", b"tf", b"lean", b"ipynb",
    b"lock",
];

/// Extensions of the documents tab.
pub const DOCUMENTS: &[&[u8]] = &[
    b"pdf",
    b"doc",
    b"docx",
    b"odt",
    b"rtf",
    b"txt",
    b"md",
    b"markdown",
    b"rst",
    b"tex",
    b"org",
    b"xls",
    b"xlsx",
    b"ods",
    b"csv",
    b"tsv",
    b"ppt",
    b"pptx",
    b"odp",
    b"key",
    b"pages",
    b"numbers",
    b"epub",
    b"mobi",
    b"djvu",
    b"xps",
    b"one",
    b"msg",
    b"eml",
];

/// Extensions of the images tab.
pub const IMAGES: &[&[u8]] = &[
    b"png", b"jpg", b"jpeg", b"gif", b"bmp", b"tif", b"tiff", b"webp", b"heic", b"heif", b"avif",
    b"svg", b"ico", b"icns", b"psd", b"xcf", b"raw", b"cr2", b"cr3", b"nef", b"arw", b"dng",
    b"orf", b"rw2", b"jxl", b"exr", b"hdr",
];

/// The type classes the tables count, in order. A name whose extension is in none of them, or
/// that has none, is in the class after them (`OTHER`).
pub const CLASSES: [&[&[u8]]; 3] = [CODE, DOCUMENTS, IMAGES];

/// Classes counted: those of `CLASSES` and the rest.
pub(crate) const K: usize = CLASSES.len() + 1;
pub(crate) const OTHER: usize = CLASSES.len();

/// The class of a folded extension.
pub(crate) fn class_of_ext(folded: &[u8]) -> usize {
    CLASSES
        .iter()
        .position(|list| list.contains(&folded))
        .unwrap_or(OTHER)
}

/// The class of a name, from its bytes.
pub(crate) fn class_of_name(name: &[u8]) -> usize {
    match extension_of(name) {
        None => OTHER,
        Some(e) => {
            let folded: Vec<u8> = e.iter().map(|&b| fold_byte(b)).collect();
            class_of_ext(&folded)
        }
    }
}

/// Keys: the empty query, each folded byte, each pair of folded bytes.
pub(crate) const KEYS: usize = 1 + 256 + 65536;

/// The key of a folded query of up to two bytes.
pub(crate) fn key_of(folded: &[u8]) -> Option<usize> {
    match *folded {
        [] => Some(0),
        [a] => Some(1 + a as usize),
        [a, b] => Some(257 + ((a as usize) << 8 | b as usize)),
        _ => None,
    }
}

/// The distinct keys of a name, the empty one included, each once.
fn keys_of(name: &[u8], out: &mut Vec<usize>) {
    out.clear();
    out.push(0);
    let mut prev: Option<u8> = None;
    for &b in name {
        let x = fold_byte(b);
        out.push(1 + x as usize);
        if let Some(p) = prev {
            out.push(257 + ((p as usize) << 8 | x as usize));
        }
        prev = Some(x);
    }
    out.sort_unstable();
    out.dedup();
}

/// For one key: living entries per class, then living folders per class.
pub(crate) type Cell = [u64; 2 * K];

/// The table over the dictionary's names, their entry counts and the folder counts it was
/// built from.
#[derive(Debug, PartialEq)]
pub(crate) struct ClassTable {
    cells: Vec<[u32; 2 * K]>,
}

impl ClassTable {
    fn build(dict: &Dictionary, exts: &Extensions, folders: &FolderNames) -> ClassTable {
        let class: Vec<u8> = (0..exts.len() as u32)
            .map(|e| class_of_ext(exts.get(e)) as u8)
            .collect();
        let cells = on_threads(
            dict.names() as u32,
            |a, b| {
                let mut cells = vec![[0u32; 2 * K]; KEYS];
                let mut keys = Vec::new();
                dict.for_names(a, b, |id: u32, name: &[u8]| {
                    let w = dict.weight(id);
                    if w == 0 {
                        return;
                    }
                    let f = folders.get(id);
                    let c = match exts.of_name(id) {
                        NO_EXT => OTHER,
                        e => class[e as usize] as usize,
                    };
                    keys_of(name, &mut keys);
                    for &k in &keys {
                        cells[k][c] += w;
                        cells[k][K + c] += f;
                    }
                });
                cells
            },
            |all, part| {
                for (x, y) in all.iter_mut().zip(&part) {
                    for (a, b) in x.iter_mut().zip(y) {
                        *a += b;
                    }
                }
            },
        );
        ClassTable { cells }
    }
}

/// Changes per key in chunks of this many keys.
const CHANGE_CHUNK: usize = 64;

/// The class tables of a snapshot: the dictionary's, built by `warm`, and the changes since.
#[derive(Clone)]
pub(crate) struct ClassCounts {
    table: Arc<OnceLock<ClassTable>>,
    /// The folder counts per name the table is built from: the directory's when these counts
    /// were made. Folder changes since are in `changes`.
    folders: FolderNames,
    changes: Vec<Option<Arc<Vec<[i32; 2 * K]>>>>,
}

impl ClassCounts {
    pub(crate) fn new(folders: FolderNames) -> ClassCounts {
        ClassCounts {
            table: Arc::new(OnceLock::new()),
            folders,
            changes: vec![None; KEYS.div_ceil(CHANGE_CHUNK)],
        }
    }

    /// Build the dictionary's table now if it is not built yet.
    pub(crate) fn warm(&self, dict: &Dictionary, exts: &Extensions) {
        self.table
            .get_or_init(|| ClassTable::build(dict, exts, &self.folders));
    }

    /// Whether the dictionary's table is built.
    pub(crate) fn built(&self) -> bool {
        self.table.get().is_some()
    }

    /// Add `entries` living entries and `folders` living folders named `name`, whose
    /// distinct folded bytes and pairs are `k1` and `k2` (as `delta::grams` gives them).
    pub(crate) fn change(
        &mut self,
        name: &[u8],
        k1: &[u8],
        k2: &[u16],
        entries: i64,
        folders: i64,
    ) {
        let c = class_of_name(name);
        let keys = std::iter::once(0)
            .chain(k1.iter().map(|&a| 1 + a as usize))
            .chain(k2.iter().map(|&p| 257 + p as usize));
        for k in keys {
            let chunk = self.changes[k / CHANGE_CHUNK]
                .get_or_insert_with(|| Arc::new(vec![[0; 2 * K]; CHANGE_CHUNK]));
            let cell = &mut Arc::make_mut(chunk)[k % CHANGE_CHUNK];
            // Wrapping: the counts of a crafted delta file may overflow; the audit reports them.
            cell[c] = cell[c].wrapping_add(entries as i32);
            cell[K + c] = cell[K + c].wrapping_add(folders as i32);
        }
    }

    /// The counts of a key, when the dictionary's table is built.
    pub(crate) fn lookup(&self, key: usize) -> Option<Cell> {
        let base = self.table.get()?.cells[key];
        let change = self.changes[key / CHANGE_CHUNK]
            .as_ref()
            .map_or([0; 2 * K], |c| c[key % CHANGE_CHUNK]);
        let mut cell = [0u64; 2 * K];
        for i in 0..2 * K {
            cell[i] = (base[i] as i64 + change[i] as i64) as u64;
        }
        Some(cell)
    }

    /// Every key's counts as a recount from `names` gives them: `(name, entries, folders)`.
    pub(crate) fn recount(names: impl Iterator<Item = (Vec<u8>, u64, u64)>) -> Vec<Cell> {
        let mut cells = vec![[0u64; 2 * K]; KEYS];
        let mut keys = Vec::new();
        for (name, w, f) in names {
            if w == 0 {
                continue;
            }
            let c = class_of_name(&name);
            keys_of(&name, &mut keys);
            for &k in &keys {
                cells[k][c] += w;
                cells[k][K + c] += f;
            }
        }
        cells
    }

    /// The class table, once built.
    pub(crate) fn sections<'a>(&'a self, s: &mut crate::pages::Sections<'a>) {
        if let Some(t) = self.table.get() {
            s.push("type class counts", &t.cells);
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.table
            .get()
            .map_or(0, |t| t.cells.len() * std::mem::size_of::<[u32; 2 * K]>())
            + self.changes.iter().flatten().count()
                * CHANGE_CHUNK
                * std::mem::size_of::<[i32; 2 * K]>()
    }
}

/// The class each of `sets` (a query's extension sets, as `exts` and `outside`) stands for, as a
/// mask of classes, when every one is a class of `CLASSES` or the rest: the sets the type tabs
/// ask for.
pub(crate) fn masks_of<'a>(
    sets: impl IntoIterator<Item = (&'a [&'a [u8]], bool)>,
) -> Option<Vec<u8>> {
    sets.into_iter()
        .map(|(exts, outside)| {
            if outside {
                static ALL: std::sync::LazyLock<Vec<&'static [u8]>> =
                    std::sync::LazyLock::new(|| CLASSES.concat());
                (exts == ALL.as_slice()).then_some(1u8 << OTHER)
            } else {
                CLASSES.iter().position(|c| *c == exts).map(|c| 1u8 << c)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_of_names() {
        assert_eq!(class_of_name(b"main.RS"), 0);
        assert_eq!(class_of_name(b"notes.txt"), 1);
        assert_eq!(class_of_name(b"a.b.PNG"), 2);
        assert_eq!(class_of_name(b"Makefile"), OTHER);
        assert_eq!(class_of_name(b".bashrc"), OTHER);
        assert_eq!(class_of_name(b"x.exe"), OTHER);
    }

    #[test]
    fn keys_are_the_distinct_bytes_and_pairs() {
        let mut k = Vec::new();
        keys_of(b"AaA", &mut k);
        assert_eq!(k, vec![0, 1 + b'a' as usize, 257 + (b'a' as usize * 257)]);
        assert_eq!(key_of(b""), Some(0));
        assert_eq!(
            key_of(b"ab"),
            Some(257 + (b'a' as usize) * 256 + b'b' as usize)
        );
        assert_eq!(key_of(b"abc"), None);
    }

    #[test]
    fn the_tab_sets_map_to_classes() {
        let other: Vec<&[u8]> = CLASSES.concat();
        let sets = [(IMAGES, false), (other.as_slice(), true)];
        assert_eq!(masks_of(sets), Some(vec![1 << 2, 1 << OTHER]));
        let odd: [(&[&[u8]], bool); 1] = [(&[b"rs"], false)];
        assert_eq!(masks_of(odd), None);
    }
}
