//! Orders by what an entry is called, not by a value of its own (`SortKey::Label`).

use crate::ext::{extension_of, NO_EXT};
use crate::fold::cmp_folded;
use crate::view::View;
use std::cmp::Ordering;

/// What entries are called in a column of a list: a folder and a file without an extension by a
/// word each, a file by the word for its extension, or by the extension itself where the table
/// has none for it. The list shows what the table says and the core sorts by it
/// (`SortKey::Label`), so that the two agree.
#[derive(Debug, PartialEq, Eq)]
pub struct Labels {
    /// Extensions, without the dot, and what files with them are called. Several may share a
    /// label.
    pub known: &'static [(&'static str, &'static str)],
    pub folder: &'static str,
    /// A file without an extension.
    pub none: &'static str,
}

impl Labels {
    /// The word for a folder, or for a file whose extension is `ext` (empty for none), in any
    /// case. `None` for an extension that is its own label.
    pub fn word(&self, is_dir: bool, ext: &[u8]) -> Option<&'static str> {
        if is_dir {
            return Some(self.folder);
        }
        if ext.is_empty() {
            return Some(self.none);
        }
        let known = |k: &&(&str, &str)| k.0.as_bytes().eq_ignore_ascii_case(ext);
        self.known.iter().find(known).map(|k| k.1)
    }

    /// The label itself. Labels are compared by `cmp_labels`, so its case says nothing.
    fn label<'a>(&self, is_dir: bool, ext: &'a [u8]) -> &'a [u8] {
        self.word(is_dir, ext).map_or(ext, str::as_bytes)
    }

    /// The label of an entry named `name`.
    pub(crate) fn of_name<'a>(&self, is_dir: bool, name: &'a [u8]) -> &'a [u8] {
        self.label(is_dir, extension_of(name).unwrap_or_default())
    }
}

/// The order of labels: by bytes, ignoring ASCII case. Labels that differ in case alone are one
/// label, unlike names, which `cmp_folded` then tells apart.
pub(crate) fn cmp_labels(a: &[u8], b: &[u8]) -> Ordering {
    if a.eq_ignore_ascii_case(b) {
        Ordering::Equal
    } else {
        cmp_folded(a, b)
    }
}

/// The place of each label among those a view's entries can have, so that rows are compared by a
/// number: equal exactly for equal labels, and ordered as `cmp_labels` orders them. Extension IDs
/// alone do not do: a new extension's ID is in order of arrival, and several share a label.
pub(super) struct LabelRanks {
    /// For no extension, then for each extension by its ID.
    of_ext: Vec<u32>,
    folder: u32,
}

impl LabelRanks {
    pub(super) fn new(view: &View<'_>, labels: &Labels) -> LabelRanks {
        let exts = view.ext_count();
        let mut order: Vec<(&[u8], usize)> = Vec::with_capacity(exts as usize + 2);
        order.push((labels.label(false, b""), 0));
        order.extend((0..exts).map(|e| (labels.label(false, view.ext_name(e)), e as usize + 1)));
        order.push((labels.label(true, b""), exts as usize + 1));
        // A stable sort: the base's extensions are in order already but for the known ones, and
        // it takes a sorted stretch as it is.
        order.sort_by(|a, b| cmp_folded(a.0, b.0));
        let mut of_ext = vec![0u32; order.len()];
        let mut rank = 0;
        for (i, &(label, slot)) in order.iter().enumerate() {
            if i > 0 && cmp_labels(order[i - 1].0, label).is_ne() {
                rank += 1;
            }
            of_ext[slot] = rank;
        }
        let folder = of_ext.pop().expect("the folders' rank");
        LabelRanks { of_ext, folder }
    }

    /// The rank of the label of a folder, or of a file named by the name ID that `name` gives,
    /// which is asked for only for a file.
    #[inline]
    pub(super) fn of(&self, view: &View<'_>, is_dir: bool, name: impl FnOnce() -> u32) -> u64 {
        if is_dir {
            return self.folder as u64;
        }
        let e = view.ext_of(name());
        // `NO_EXT` is the greatest ID, so one past it is slot 0.
        const { assert!(NO_EXT == u32::MAX) };
        self.of_ext[e.wrapping_add(1) as usize] as u64
    }
}
