//! What the window does, without a toolkit: the shared core of the desktop and Android apps.
//!
//! The Iced window (`crates/ui`) re-exports these modules, so its code names them as before
//! (`crate::data`). Nothing here may depend on a UI toolkit or a desktop-only crate.

pub mod actions;
pub mod aside;
pub mod columns;
pub mod data;
pub mod disk;
pub mod filters;
pub mod fit;
pub mod headless;
pub mod home;
pub mod inside;
pub mod jump;
pub mod keys;
pub mod menu;
pub mod motion;
pub mod pace;
pub mod pages;
pub mod places;
pub mod procs;
pub mod query;
pub mod rest;
pub mod results;
pub mod running;
pub mod search;
pub mod settings;
pub mod sheet;
pub mod status;
pub mod store;
pub mod suggest;
pub mod sums;
pub mod themes;
pub mod tidy;
pub mod tokens;
pub mod touch;
pub mod treemap;

use engine::FileType;

pub fn type_name(t: FileType) -> &'static str {
    match t {
        FileType::Folders => "Folders",
        FileType::Code => "Code",
        FileType::Documents => "Documents",
        FileType::Images => "Images",
        FileType::Other => "Other",
        FileType::Apps => "Apps",
    }
}

/// `n` of what `one` names: "1 file", "2,345 files".
pub fn counted(n: u64, one: &str) -> String {
    format!("{} {one}{}", group(n), if n == 1 { "" } else { "s" })
}

/// 21290 -> "21,290".
pub fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
