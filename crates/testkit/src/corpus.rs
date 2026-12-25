//! A synthetic file tree for tests and benches that need an index of a given size: seeded, the
//! same on every machine, shaped roughly like a real volume (names that repeat across folders
//! with a long numbered tail, common extensions, sizes up to 16 MiB, a year of modified times,
//! deep chains as well as wide folders). The bench gates count work on these trees, so a change
//! to the generator changes their baselines.

use crate::Rng;

/// One entry, in input order: every folder comes before what it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The position of the folder this entry is in, or `None` at the top.
    pub parent: Option<u32>,
    pub name: Vec<u8>,
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
}

pub const STEMS: &[&str] = &[
    "report", "config", "index", "main", "readme", "photo", "invoice", "notes", "backup", "data",
    "test", "build", "draft", "music", "video", "lib", "module", "settings", "cache", "log",
];
const EXTS: &[&str] = &[
    "txt", "rs", "json", "jpg", "pdf", "md", "log", "dll", "png", "toml",
];

/// `n` entries of the default `Shape` from `seed`.
pub fn tree(n: usize, seed: u64) -> Vec<Entry> {
    Shape::default().tree(n, seed)
}

/// What differs between the trees.
pub struct Shape {
    /// One entry in this many is at the top.
    pub top: u64,
    /// How far back among the folders a parent is drawn, recent ones likelier.
    pub back: u64,
    /// How many numbers a name's tail is drawn from.
    pub numbers: u64,
    /// A file's size.
    pub size: fn(&mut Rng) -> u64,
}

impl Default for Shape {
    fn default() -> Shape {
        Shape {
            top: 50,
            back: 64,
            numbers: 5_000,
            size: |r| r.below(1 << 24),
        }
    }
}

impl Shape {
    /// `n` entries from `seed`. One in twelve is a folder; no two entries of a folder share a
    /// name (compared without case).
    pub fn tree(&self, n: usize, seed: u64) -> Vec<Entry> {
        let mut r = Rng(seed | 1);
        let mut out: Vec<Entry> = Vec::with_capacity(n);
        let mut folders: Vec<u32> = Vec::new();
        let mut taken: std::collections::HashSet<(Option<u32>, Vec<u8>)> = Default::default();
        while out.len() < n {
            let parent = if folders.is_empty() || r.below(self.top) == 0 {
                None
            } else {
                // Recent folders are likelier parents: deep chains as well as wide ones.
                let back = (r.below(self.back) * r.below(self.back) / self.back) as usize;
                Some(folders[folders.len() - 1 - back.min(folders.len() - 1)])
            };
            let mut name = r.pick(STEMS).as_bytes().to_vec();
            let is_dir = r.below(12) == 0;
            if r.below(3) != 0 {
                name.extend_from_slice(format!("_{}", r.below(self.numbers)).as_bytes());
            }
            if !is_dir {
                name.push(b'.');
                name.extend_from_slice(r.pick(EXTS).as_bytes());
            }
            if r.below(4) == 0 {
                name[0] = name[0].to_ascii_uppercase();
            }
            if !taken.insert((parent, name.to_ascii_lowercase())) {
                continue;
            }
            let size = if is_dir { 0 } else { (self.size)(&mut r) };
            let modified = 1_700_000_000 + r.below(400 * 86_400) as i64;
            if is_dir {
                folders.push(out.len() as u32);
            }
            out.push(Entry {
                parent,
                name,
                is_dir,
                size,
                modified,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_tree_is_the_same_for_a_seed_and_folders_come_first() {
        let a = super::tree(5_000, 7);
        assert_eq!(a, super::tree(5_000, 7));
        assert_ne!(a, super::tree(5_000, 8));
        for e in &a {
            if let Some(p) = e.parent {
                assert!(a[p as usize].is_dir);
            }
        }
        assert!(a.iter().filter(|e| e.is_dir).count() > 200);
    }
}
