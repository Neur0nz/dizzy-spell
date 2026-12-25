//! What the tests of the walk's parts share.

use super::options::WalkOptions;
use super::walk;
use super::walked::Walked;
use crate::settings::{Attributes, IndexSettings};
use std::path::Path;

pub fn walk_with(root: &Path, attributes: Attributes) -> Walked {
    let opt = WalkOptions {
        settings: IndexSettings {
            attributes,
            ..IndexSettings::default()
        },
        ..WalkOptions::default()
    };
    walk(&[root.to_path_buf()], &opt).unwrap()
}
