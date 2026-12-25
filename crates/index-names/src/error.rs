//! The errors a build or a query can return.

use crate::attr::AttrSet;
use crate::needle::MAX_NEEDLE;
use std::fmt;

/// Why a build was refused.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum BuildError {
    /// A name was empty.
    EmptyName,
    /// A name contained the separator byte.
    SeparatorInName,
    /// The names do not fit in 4 GiB, one name's entry count does not fit in 32 bits, the list
    /// has 2^32 - 1 or more entries, or a column's packed values exceed 4 GiB.
    TooLarge,
    /// The entry at this position has a parent that is not a folder or does not lead to the
    /// root. See `Base::build`.
    BadParent(usize),
    /// The entry at this position repeats, byte for byte, the name of another child of its
    /// folder that is earlier in the list. Of all such entries it is the earliest. See
    /// `Base::build`.
    DuplicateName(usize),
    /// Parts read back from files do not fit together. Says what is wrong.
    Damaged(String),
    /// A scratch file a build under a memory limit puts part of its work in could not be
    /// written or read back. Says which and why.
    Scratch(String),
    /// Neither the memory nor the drive has room for the index. Says what it would take.
    NoRoom(String),
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildError::EmptyName => write!(f, "a name is empty"),
            BuildError::SeparatorInName => write!(f, "a name contains the separator byte"),
            BuildError::TooLarge => write!(f, "the entries or their names are too many to index"),
            BuildError::BadParent(i) => write!(
                f,
                "the entry at position {i} has a parent that is not a folder or does not lead to the root"
            ),
            BuildError::DuplicateName(i) => write!(
                f,
                "the entry at position {i} has the same name as another child of its folder"
            ),
            BuildError::Damaged(why) => write!(f, "the parts of a base do not fit together: {why}"),
            BuildError::NoRoom(why) => f.write_str(why),
            BuildError::Scratch(why) => write!(f, "a scratch file failed: {why}"),
        }
    }
}

impl std::error::Error for BuildError {}

/// Why a query was refused. Each invalid field has its own value so a caller can say which.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum QueryError {
    /// The text was empty once folded.
    EmptyText,
    /// The text was longer than `MAX_NEEDLE` bytes once folded.
    TextTooLong,
    /// The text contained the separator byte.
    SeparatorInText,
    /// The extension was empty, or contained the separator or a `.`. See `BaseQuery::query`.
    BadExtension,
    /// The scope was not a folder number. See `BaseQuery::query`.
    UnknownScope,
    /// The query filters or sorts by an attribute the index does not keep (see
    /// `Snapshot::attrs`): the first such one, alone.
    NotIndexed(AttrSet),
    /// The query names a set of names (`RowQuery::names`) where name IDs mean nothing: the
    /// tiny profile's file.
    NamesUnsupported,
    /// The index answers no query with a folder set (`RowQuery::within`): the tiny profile's.
    NoFolderSet,
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::EmptyText => write!(f, "the text to search for is empty"),
            QueryError::TextTooLong => write!(
                f,
                "the text to search for is longer than {MAX_NEEDLE} bytes once folded"
            ),
            QueryError::SeparatorInText => {
                write!(f, "the text to search for contains the separator byte")
            }
            QueryError::BadExtension => write!(
                f,
                "the extension is empty or contains a dot or the separator byte"
            ),
            QueryError::UnknownScope => write!(f, "the scope is not a folder"),
            QueryError::NotIndexed(a) => write!(f, "{} not indexed", not_indexed(*a)),
            QueryError::NamesUnsupported => write!(f, "a set of names is not supported here"),
            QueryError::NoFolderSet => write!(
                f,
                "folder words such as docs/report need more memory than the tiny profile keeps"
            ),
        }
    }
}

impl std::error::Error for QueryError {}

/// The attribute a `NotIndexed` names, with its verb.
fn not_indexed(a: AttrSet) -> &'static str {
    match a {
        AttrSet::CREATED => "the created time is",
        AttrSet::ACCESSED => "the accessed time is",
        AttrSet::OWNER => "the owner is",
        AttrSet::FLAGS => "the hidden, read-only and system flags are",
        _ => "an attribute is",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Every message is a sentence of its own, without a run of blanks from a broken line.
    fn distinct(messages: &[String]) {
        assert!(
            messages.iter().all(|m| !m.is_empty() && !m.contains("  ")),
            "{messages:?}"
        );
        let set: HashSet<&String> = messages.iter().collect();
        assert_eq!(set.len(), messages.len(), "{messages:?}");
    }

    #[test]
    fn every_build_error_has_its_own_message() {
        let all: [&dyn std::error::Error; 8] = [
            &BuildError::EmptyName,
            &BuildError::SeparatorInName,
            &BuildError::TooLarge,
            &BuildError::BadParent(7),
            &BuildError::DuplicateName(7),
            &BuildError::Damaged("why".into()),
            &BuildError::Scratch("why".into()),
            &BuildError::NoRoom("why".into()),
        ];
        distinct(&all.map(|e| e.to_string()));
        assert!(BuildError::BadParent(41).to_string().contains("41"));
        assert!(BuildError::DuplicateName(42).to_string().contains("42"));
    }

    #[test]
    fn every_query_error_has_its_own_message() {
        let all: [&dyn std::error::Error; 11] = [
            &QueryError::EmptyText,
            &QueryError::TextTooLong,
            &QueryError::SeparatorInText,
            &QueryError::BadExtension,
            &QueryError::UnknownScope,
            &QueryError::NotIndexed(AttrSet::CREATED),
            &QueryError::NotIndexed(AttrSet::ACCESSED),
            &QueryError::NotIndexed(AttrSet::OWNER),
            &QueryError::NotIndexed(AttrSet::FLAGS),
            &QueryError::NamesUnsupported,
            &QueryError::NoFolderSet,
        ];
        distinct(&all.map(|e| e.to_string()));
    }
}
