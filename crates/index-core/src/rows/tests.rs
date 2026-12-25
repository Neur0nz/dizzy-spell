use super::exec::Exec;
use super::filter::Filter;
use super::labels::Labels;
use super::names::{NameTest, Names};
use super::query::{
    Expand, ExtSet, Kind, NameMatch, Order, QueryWatch, RowHits, RowOptions, RowQuery, SortKey,
};
use super::runs::{OPENED, TESTED};
use super::sink::{Best, Collect, Sink, Wide};
use crate::attr::{Attr, AttrSet, Attrs};
use crate::base::tests::{cut, path_text, sample};
use crate::base::{Base, Span, ROOT};
use crate::base::{BuildOptions, EntryInput, NO_PARENT};
use crate::base_query::BaseQuery;
use crate::error::QueryError;
use crate::fold::Fold;
use crate::needle::Needle;
use crate::needle::MAX_NEEDLE;
use crate::search::KernelChoice;
use crate::search::Options;
use crate::snapshot::Snapshot;
use crate::tree::pos;
use crate::tree::{FolderId, PosRange};
use crate::view::{Hit, RowRef, View};
use std::cell::{Cell, OnceCell};
use std::collections::HashSet;
use std::sync::Arc;

/// All on, all off, all on with each switch changed in turn, and all on with the scope
/// tested row by row while the rows come from the lists.
pub(crate) fn configs() -> Vec<RowOptions> {
    let on = RowOptions::default();
    vec![
        on,
        RowOptions::all_off(),
        RowOptions {
            names: Options::all_off(),
            ..on
        },
        RowOptions {
            names: {
                let mut o = Options::default();
                o.kernel = KernelChoice::Scalar;
                o
            },
            ..on
        },
        RowOptions {
            expand: Expand::Rows,
            ..on
        },
        RowOptions {
            expand: Expand::Lists,
            ..on
        },
        RowOptions {
            scope_rows: false,
            ..on
        },
        RowOptions {
            zone_maps: false,
            ..on
        },
        RowOptions {
            early_exit: false,
            ..on
        },
        RowOptions { top_k: false, ..on },
        RowOptions {
            folder_rows: false,
            ..on
        },
        RowOptions {
            key_bounds: false,
            ..on
        },
        RowOptions {
            direct_names: false,
            ..on
        },
        RowOptions {
            block_decode: false,
            ..on
        },
        RowOptions {
            walk_lanes: false,
            ..on
        },
        RowOptions {
            walk_lanes: false,
            expand: Expand::Rows,
            ..on
        },
        RowOptions {
            scope_rows: false,
            expand: Expand::Lists,
            ..on
        },
        RowOptions {
            expand: Expand::Lists,
            ..RowOptions::all_off()
        },
        RowOptions {
            order_map: false,
            ..on
        },
        RowOptions {
            subtree_hint: false,
            ..on
        },
        RowOptions {
            dead_counts: false,
            ..on
        },
        RowOptions {
            delta_merge: false,
            ..on
        },
        RowOptions {
            run_headers: false,
            ..on
        },
        RowOptions {
            run_headers: false,
            zone_maps: false,
            key_bounds: false,
            ..on
        },
        RowOptions {
            order_map: false,
            scope_rows: false,
            expand: Expand::Lists,
            ..on
        },
    ]
}

/// The sample tree cut three ways, so that the same query crosses segment and block edges
/// in different places.
fn bases() -> Vec<Base> {
    [(1 << 20, 256), (4, 3), (1, 1), (7, 2)]
        .into_iter()
        .map(|(s, b)| Base::build(&sample(), &cut(s, b)).unwrap())
        .collect()
}

fn q() -> RowQuery<'static> {
    RowQuery {
        limit: 100,
        ..RowQuery::default()
    }
}

fn by(key: SortKey, descending: bool) -> Order {
    Order { key, descending }
}

/// Run `query` on every cut of the sample tree under every configuration, with and without
/// the total, and require exactly these rows and this total.
fn expect(query: RowQuery<'_>, total: u64, rows: &[&str]) {
    for base in bases() {
        for opt in configs() {
            for want_total in [true, false] {
                let query = RowQuery {
                    want_total,
                    ..query
                };
                let hits = base.query(&query, &opt).unwrap();
                let got: Vec<String> = hits.rows.iter().map(|&id| path_text(&base, id)).collect();
                assert_eq!(got, rows, "{query:?} {opt:?}");
                assert_eq!(hits.total, want_total.then_some(total), "{query:?} {opt:?}");
            }
        }
    }
}

const TREE_ORDER: [&str; 12] = [
    "docs",
    "Docs.zip",
    "empty",
    "main.rs",
    "README",
    "src",
    "docs/a.txt",
    "docs/B.txt",
    "docs/sub",
    "docs/sub/deep.rs",
    "src/lib.rs",
    "src/main.rs",
];

#[test]
fn no_condition_returns_everything_in_tree_order() {
    expect(q(), 12, &TREE_ORDER);
    let mut reversed = TREE_ORDER;
    reversed.reverse();
    expect(
        RowQuery {
            order: by(SortKey::Tree, true),
            ..q()
        },
        12,
        &reversed,
    );
}

#[test]
fn text_matches_names_ignoring_case() {
    expect(
        RowQuery {
            text: Some(b"DOC"),
            ..q()
        },
        2,
        &["docs", "Docs.zip"],
    );
    expect(
        RowQuery {
            text: Some(b"main.rs"),
            ..q()
        },
        2,
        &["main.rs", "src/main.rs"],
    );
    expect(
        RowQuery {
            text: Some(b"zzz"),
            ..q()
        },
        0,
        &[],
    );
    // One byte: the count tables answer the total.
    expect(
        RowQuery {
            text: Some(b"m"),
            ..q()
        },
        4,
        &["empty", "main.rs", "README", "src/main.rs"],
    );
}

#[test]
fn a_set_of_names_limits_the_rows_like_any_other_name_condition() {
    for base in bases() {
        let dict = base.names.dictionary();
        let mut bits = vec![0u64; dict.names().div_ceil(64)];
        for name in [&b"main.rs"[..], b"a.txt"] {
            let id = dict.find(name).unwrap();
            bits[id as usize / 64] |= 1 << (id % 64);
        }
        for opt in configs() {
            for want_total in [true, false] {
                for kind in [Kind::Any, Kind::Files] {
                    let query = RowQuery {
                        names: Some(&bits),
                        want_total,
                        kind,
                        ..q()
                    };
                    let hits = base.query(&query, &opt).unwrap();
                    let got: Vec<String> =
                        hits.rows.iter().map(|&id| path_text(&base, id)).collect();
                    assert_eq!(got, ["main.rs", "docs/a.txt", "src/main.rs"], "{opt:?}");
                    assert_eq!(hits.total, want_total.then_some(3));
                    // With a word as well, both hold.
                    let query = RowQuery {
                        text: Some(b"main"),
                        ..query
                    };
                    let hits = base.query(&query, &opt).unwrap();
                    assert_eq!(hits.rows.len(), 2, "{opt:?}");
                }
            }
        }
        // An empty set matches nothing.
        let none = vec![0u64; bits.len()];
        let query = RowQuery {
            names: Some(&none),
            ..q()
        };
        let hits = base.query(&query, &RowOptions::default()).unwrap();
        assert!(hits.rows.is_empty());
        assert_eq!(hits.total, Some(0));
    }
}

#[test]
fn name_order_is_dictionary_order_with_ties_in_tree_order() {
    let ascending = [
        "docs/a.txt",
        "docs/B.txt",
        "docs/sub/deep.rs",
        "docs",
        "Docs.zip",
        "empty",
        "src/lib.rs",
        "main.rs",
        "src/main.rs",
        "README",
        "src",
        "docs/sub",
    ];
    expect(
        RowQuery {
            order: by(SortKey::Name, false),
            ..q()
        },
        12,
        &ascending,
    );
    // Descending reverses the names; the two main.rs keep their tree order.
    let descending = [
        "docs/sub",
        "src",
        "README",
        "main.rs",
        "src/main.rs",
        "src/lib.rs",
        "empty",
        "Docs.zip",
        "docs",
        "docs/sub/deep.rs",
        "docs/B.txt",
        "docs/a.txt",
    ];
    expect(
        RowQuery {
            order: by(SortKey::Name, true),
            ..q()
        },
        12,
        &descending,
    );
    expect(
        RowQuery {
            text: Some(b"S"),
            order: by(SortKey::Name, false),
            ..q()
        },
        8,
        &[
            "docs/sub/deep.rs",
            "docs",
            "Docs.zip",
            "src/lib.rs",
            "main.rs",
            "src/main.rs",
            "src",
            "docs/sub",
        ],
    );
}

#[test]
fn a_window_that_fills_early_still_reports_the_whole_total() {
    // Four bytes, so no count table holds the total: the names after the window still
    // have to be found and their entries counted.
    expect(
        RowQuery {
            text: Some(b"docs"),
            order: by(SortKey::Name, false),
            limit: 1,
            ..q()
        },
        2,
        &["docs"],
    );
    expect(
        RowQuery {
            text: Some(b"main"),
            order: by(SortKey::Name, false),
            limit: 1,
            ..q()
        },
        2,
        &["main.rs"],
    );
    // The same with an extension, which no table counts either.
    expect(
        RowQuery {
            ext: Some(b"rs"),
            order: by(SortKey::Name, false),
            limit: 1,
            ..q()
        },
        4,
        &["docs/sub/deep.rs"],
    );
    // And in tree order, where a walk fills the window.
    expect(
        RowQuery {
            text: Some(b"main"),
            limit: 1,
            ..q()
        },
        2,
        &["main.rs"],
    );
}

#[test]
fn the_extension_is_compared_ignoring_case() {
    expect(
        RowQuery {
            ext: Some(b"RS"),
            ..q()
        },
        4,
        &["main.rs", "docs/sub/deep.rs", "src/lib.rs", "src/main.rs"],
    );
    expect(
        RowQuery {
            ext: Some(b"zip"),
            ..q()
        },
        1,
        &["Docs.zip"],
    );
    expect(
        RowQuery {
            ext: Some(b"nope"),
            ..q()
        },
        0,
        &[],
    );
    expect(
        RowQuery {
            text: Some(b"a"),
            ext: Some(b"rs"),
            order: by(SortKey::Name, false),
            ..q()
        },
        2,
        &["main.rs", "src/main.rs"],
    );
}

#[test]
fn a_scope_holds_everything_beneath_the_folder_and_not_the_folder() {
    let docs = RowQuery {
        scope: Some(1),
        ..q()
    };
    expect(
        docs,
        4,
        &["docs/a.txt", "docs/B.txt", "docs/sub", "docs/sub/deep.rs"],
    );
    expect(
        RowQuery {
            scope: Some(2),
            ..q()
        },
        1,
        &["docs/sub/deep.rs"],
    );
    expect(
        RowQuery {
            scope: Some(3),
            ..q()
        },
        0,
        &[],
    );
    expect(
        RowQuery {
            scope: Some(4),
            order: by(SortKey::Name, true),
            ..q()
        },
        2,
        &["src/main.rs", "src/lib.rs"],
    );
    expect(
        RowQuery {
            scope: Some(0),
            ..q()
        },
        12,
        &TREE_ORDER,
    );
    expect(
        RowQuery {
            scope: Some(1),
            text: Some(b"t"),
            order: by(SortKey::Attr(Attr::Size), true),
            ..q()
        },
        2,
        &["docs/B.txt", "docs/a.txt"],
    );
    // main.rs occurs inside and outside the scope.
    expect(
        RowQuery {
            scope: Some(4),
            text: Some(b"main"),
            order: by(SortKey::Name, false),
            ..q()
        },
        1,
        &["src/main.rs"],
    );
}

#[test]
fn a_total_under_a_scope_counts_only_the_rows_in_the_scope() {
    // Nothing is asked for but the total, so no row is wanted and every path only counts.
    // One of the two main.rs is outside the scope. With the scope tested row by row and the
    // rows taken from the lists, the count must still leave it out.
    for order in [
        by(SortKey::Name, false),
        by(SortKey::Attr(Attr::Size), true),
    ] {
        expect(
            RowQuery {
                scope: Some(4),
                text: Some(b"main"),
                order,
                limit: 0,
                ..q()
            },
            1,
            &[],
        );
        // After the window has filled, the remaining names are only counted: lib.rs fills
        // it, and of the two main.rs only the one in src may be counted.
        expect(
            RowQuery {
                scope: Some(4),
                ext: Some(b"rs"),
                order,
                limit: 1,
                ..q()
            },
            2,
            &[if order.key == SortKey::Name {
                "src/lib.rs"
            } else {
                "src/main.rs"
            }],
        );
    }
    // The same without a name condition.
    expect(
        RowQuery {
            scope: Some(1),
            order: by(SortKey::Name, false),
            limit: 0,
            ..q()
        },
        4,
        &[],
    );
}

#[test]
fn kind_keeps_files_or_folders() {
    expect(
        RowQuery {
            kind: Kind::Folders,
            ..q()
        },
        4,
        &["docs", "empty", "src", "docs/sub"],
    );
    expect(
        RowQuery {
            kind: Kind::Files,
            order: by(SortKey::Name, false),
            limit: 3,
            ..q()
        },
        8,
        &["docs/a.txt", "docs/B.txt", "docs/sub/deep.rs"],
    );
}

#[test]
fn ranges_include_both_ends() {
    expect(
        RowQuery {
            size: Some((5, 10)),
            ..q()
        },
        5,
        &[
            "main.rs",
            "docs/a.txt",
            "docs/sub/deep.rs",
            "src/lib.rs",
            "src/main.rs",
        ],
    );
    expect(
        RowQuery {
            modified: Some((-5, 90)),
            ..q()
        },
        6,
        &[
            "docs",
            "empty",
            "README",
            "src",
            "docs/sub",
            "docs/sub/deep.rs",
        ],
    );
    expect(
        RowQuery {
            size: Some((1, u64::MAX)),
            modified: Some((i64::MIN, 100)),
            ..q()
        },
        3,
        &["README", "docs/a.txt", "docs/sub/deep.rs"],
    );
    expect(
        RowQuery {
            size: Some((1000, 1000)),
            ..q()
        },
        1,
        &["Docs.zip"],
    );
    // A range whose low end is above its high end holds nothing.
    expect(
        RowQuery {
            size: Some((10, 5)),
            ..q()
        },
        0,
        &[],
    );
    expect(
        RowQuery {
            modified: Some((1, 0)),
            ..q()
        },
        0,
        &[],
    );
    expect(
        RowQuery {
            size: Some((2000, 3000)),
            ..q()
        },
        0,
        &[],
    );
}

#[test]
fn size_and_time_orders_break_ties_in_tree_order() {
    expect(
        RowQuery {
            order: by(SortKey::Attr(Attr::Size), true),
            limit: 3,
            ..q()
        },
        12,
        &["Docs.zip", "docs/B.txt", "docs/a.txt"],
    );
    // Four folders of size 0, in tree order, come first.
    expect(
        RowQuery {
            order: by(SortKey::Attr(Attr::Size), false),
            limit: 6,
            ..q()
        },
        12,
        &[
            "docs",
            "empty",
            "src",
            "docs/sub",
            "README",
            "docs/sub/deep.rs",
        ],
    );
    // Descending, the same four are last and still in tree order.
    expect(
        RowQuery {
            order: by(SortKey::Attr(Attr::Size), true),
            offset: 7,
            ..q()
        },
        12,
        &["README", "docs", "empty", "src", "docs/sub"],
    );
    expect(
        RowQuery {
            order: by(SortKey::Attr(Attr::Modified), true),
            ..q()
        },
        12,
        &[
            "src/main.rs",
            "src/lib.rs",
            "main.rs",
            "Docs.zip",
            "docs/B.txt",
            "docs/a.txt",
            "docs",
            "src",
            "docs/sub",
            "empty",
            "docs/sub/deep.rs",
            "README",
        ],
    );
    expect(
        RowQuery {
            order: by(SortKey::Attr(Attr::Modified), false),
            kind: Kind::Files,
            limit: 2,
            ..q()
        },
        8,
        &["README", "docs/sub/deep.rs"],
    );
}

/// Labels for the extensions of these trees: `.zip` and `.e` are called as `.txt` files are,
/// which go by their extension.
static LABELS: Labels = Labels {
    known: &[("rs", "Rust"), ("zip", "TxT"), ("e", "TXT")],
    folder: "Folder",
    none: "File",
};

/// Every extension by itself, folders and files without one first.
static EXTENSIONS: Labels = Labels {
    known: &[],
    folder: "",
    none: "",
};

#[test]
fn label_order_groups_rows_by_what_they_are_called() {
    let file = ["README"];
    let folder = ["docs", "empty", "src", "docs/sub"];
    let rust = ["main.rs", "docs/sub/deep.rs", "src/lib.rs", "src/main.rs"];
    let txt = ["Docs.zip", "docs/a.txt", "docs/B.txt"];
    let up = [&file[..], &folder[..], &rust[..], &txt[..]];
    let down = [&txt[..], &rust[..], &folder[..], &file[..]];
    for (groups, descending) in [(up, false), (down, true)] {
        let query = RowQuery {
            order: by(SortKey::Label(&LABELS), descending),
            ..q()
        };
        expect(query, 12, &groups.concat());
    }
}

/// The IDs of extensions that came with changes are in order of arrival, after the base's.
#[test]
fn a_new_extension_sorts_by_its_label_and_not_by_when_it_came() {
    use crate::writer::{Writer, WriterOptions};
    let base = Base::build(&sample(), &cut(4, 3)).unwrap();
    let mut w = Writer::new(&Snapshot::new(Arc::new(base)), WriterOptions::default());
    for name in ["new.zz", "new.sh", "new.AA", "new.e"] {
        w.put_file(ROOT, name.as_bytes(), 0, 0).unwrap();
    }
    let s = w.publish().unwrap();
    let by_ext = [
        "README", "new.AA", "new.e", "main.rs", "new.sh", "Docs.zip", "new.zz",
    ];
    // "new.e" is called as text files are: with "Docs.zip", which is before it in the folder.
    let by_label = [
        "new.AA", "README", "main.rs", "new.sh", "Docs.zip", "new.e", "new.zz",
    ];
    for (labels, want) in [(&EXTENSIONS, by_ext), (&LABELS, by_label)] {
        for opt in configs() {
            let query = RowQuery {
                order: by(SortKey::Label(labels), false),
                kind: Kind::Files,
                ..q()
            };
            let hits = s.query(&query, &opt).unwrap();
            let mut got: Vec<String> = Vec::new();
            for &hit in &hits.rows {
                // Those beside the new ones, in the root.
                if let [name] = &s.path(hit).unwrap()[..] {
                    got.push(String::from_utf8(name.to_vec()).unwrap());
                }
            }
            assert_eq!(got, want, "{opt:?}");
        }
    }
}

#[test]
fn windows_are_slices_of_one_list() {
    for (order, full) in [
        (by(SortKey::Tree, false), TREE_ORDER.to_vec()),
        (
            by(SortKey::Attr(Attr::Modified), true),
            vec![
                "src/main.rs",
                "src/lib.rs",
                "main.rs",
                "Docs.zip",
                "docs/B.txt",
                "docs/a.txt",
                "docs",
                "src",
                "docs/sub",
                "empty",
                "docs/sub/deep.rs",
                "README",
            ],
        ),
    ] {
        for offset in [0usize, 1, 5, 11, 12, 13, usize::MAX] {
            for limit in [0usize, 1, 4, 12, usize::MAX] {
                let want: Vec<&str> = full.iter().copied().skip(offset).take(limit).collect();
                expect(
                    RowQuery {
                        order,
                        offset,
                        limit,
                        ..q()
                    },
                    12,
                    &want,
                );
            }
        }
    }
}

#[test]
fn each_invalid_query_returns_its_own_error() {
    let long = [b'a'; MAX_NEEDLE + 1];
    let cases: Vec<(RowQuery<'_>, QueryError)> = vec![
        (
            RowQuery {
                text: Some(b""),
                ..q()
            },
            QueryError::EmptyText,
        ),
        (
            RowQuery {
                text: Some(&long),
                ..q()
            },
            QueryError::TextTooLong,
        ),
        (
            RowQuery {
                text: Some(b"a\0b"),
                ..q()
            },
            QueryError::SeparatorInText,
        ),
        (
            RowQuery {
                ext: Some(b""),
                ..q()
            },
            QueryError::BadExtension,
        ),
        (
            RowQuery {
                ext: Some(b"tar.gz"),
                ..q()
            },
            QueryError::BadExtension,
        ),
        (
            RowQuery {
                ext: Some(b"r\0s"),
                ..q()
            },
            QueryError::BadExtension,
        ),
        (
            RowQuery {
                scope: Some(5),
                ..q()
            },
            QueryError::UnknownScope,
        ),
        (
            RowQuery {
                scope: Some(u32::MAX),
                ..q()
            },
            QueryError::UnknownScope,
        ),
        // Optional attributes no index keeps yet: refused, never answered as if every
        // value were zero or unknown.
        (
            RowQuery {
                created: Some((0, 10)),
                ..q()
            },
            QueryError::NotIndexed(AttrSet::CREATED),
        ),
        (
            RowQuery {
                created: Some((10, 0)),
                ..q()
            },
            QueryError::NotIndexed(AttrSet::CREATED),
        ),
        (
            RowQuery {
                accessed: Some((i64::MIN, i64::MAX)),
                ..q()
            },
            QueryError::NotIndexed(AttrSet::ACCESSED),
        ),
        (
            RowQuery {
                owner: Some(0),
                ..q()
            },
            QueryError::NotIndexed(AttrSet::OWNER),
        ),
        (
            RowQuery {
                flags: Some((Attrs::HIDDEN, 0)),
                ..q()
            },
            QueryError::NotIndexed(AttrSet::FLAGS),
        ),
        (
            RowQuery {
                owner: Some(7),
                flags: Some((0, 0)),
                created: Some((0, 0)),
                ..q()
            },
            QueryError::NotIndexed(AttrSet::CREATED),
        ),
        (
            RowQuery {
                order: by(SortKey::Attr(Attr::Created), false),
                ..q()
            },
            QueryError::NotIndexed(AttrSet::CREATED),
        ),
        (
            RowQuery {
                order: by(SortKey::Attr(Attr::Accessed), true),
                ..q()
            },
            QueryError::NotIndexed(AttrSet::ACCESSED),
        ),
        (
            RowQuery {
                order: by(SortKey::Attr(Attr::Owner), false),
                ..q()
            },
            QueryError::NotIndexed(AttrSet::OWNER),
        ),
    ];
    for base in bases() {
        assert_eq!(base.attrs(), AttrSet::EMPTY);
        for opt in configs() {
            for (query, error) in &cases {
                assert_eq!(base.query(query, &opt), Err(*error), "{query:?}");
                // An invalid query is an error even when it asks for nothing, and even
                // when another condition could never be met.
                let nothing = RowQuery {
                    limit: 0,
                    want_total: false,
                    size: Some((1, 0)),
                    ..*query
                };
                assert_eq!(base.query(&nothing, &opt), Err(*error), "{nothing:?}");
            }
        }
    }
}

/// The sample tree keeping `attrs`, with attributes of its own per entry: created and
/// owner from the entry's place, accessed the negated modified time, hidden on names
/// starting with a lower-case letter, read-only on folders.
fn sample_with(attrs: AttrSet, segment_rows: usize, block_rows: usize) -> Base {
    let entries = sample();
    let extra: Vec<Attrs> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| Attrs {
            created: if i == 3 {
                Attrs::UNKNOWN_TIME
            } else {
                10 * i as i64
            },
            accessed: -e.modified,
            owner: (i % 3) as u32,
            flags: (if e.name[0].is_ascii_lowercase() {
                Attrs::HIDDEN
            } else {
                0
            }) | (if e.is_dir { Attrs::READONLY } else { 0 }),
        })
        .collect();
    let mut opt = cut(segment_rows, block_rows);
    opt.attrs = attrs;
    Base::build_attrs(&entries, &extra, &opt).unwrap()
}

#[test]
fn optional_attributes_are_refused_exactly_where_not_kept() {
    let queries: [(AttrSet, RowQuery<'_>); 8] = [
        (
            AttrSet::CREATED,
            RowQuery {
                created: Some((0, 10)),
                ..q()
            },
        ),
        (
            AttrSet::ACCESSED,
            RowQuery {
                accessed: Some((i64::MIN, i64::MAX)),
                ..q()
            },
        ),
        (
            AttrSet::OWNER,
            RowQuery {
                owner: Some(0),
                ..q()
            },
        ),
        (
            AttrSet::FLAGS,
            RowQuery {
                flags: Some((Attrs::HIDDEN, 0)),
                ..q()
            },
        ),
        (
            AttrSet::CREATED,
            RowQuery {
                order: by(SortKey::Attr(Attr::Created), false),
                ..q()
            },
        ),
        (
            AttrSet::ACCESSED,
            RowQuery {
                order: by(SortKey::Attr(Attr::Accessed), true),
                ..q()
            },
        ),
        (
            AttrSet::OWNER,
            RowQuery {
                order: by(SortKey::Attr(Attr::Owner), false),
                ..q()
            },
        ),
        (
            AttrSet::FLAGS,
            RowQuery {
                order: by(SortKey::Flags, false),
                ..q()
            },
        ),
    ];
    for attrs in crate::base::tests::attr_sets() {
        let base = sample_with(attrs, 4, 3);
        assert_eq!(base.attrs(), attrs);
        for (needs, query) in &queries {
            for opt in configs() {
                let got = base.query(query, &opt);
                if attrs.contains(*needs) {
                    assert!(got.is_ok(), "{query:?} on {attrs:?}");
                } else {
                    assert_eq!(got, Err(QueryError::NotIndexed(*needs)), "{attrs:?}");
                }
            }
        }
    }
}

#[test]
fn rows_are_filtered_and_sorted_by_the_optional_attributes() {
    let all = crate::base::tests::ALL_ATTRS;
    let cases: Vec<(RowQuery<'_>, &[&str])> = vec![
        // Hidden: names starting with a lower-case letter.
        (
            RowQuery {
                flags: Some((Attrs::HIDDEN, Attrs::HIDDEN)),
                kind: Kind::Files,
                ..q()
            },
            &[
                "main.rs",
                "docs/a.txt",
                "docs/sub/deep.rs",
                "src/lib.rs",
                "src/main.rs",
            ],
        ),
        // Read-only and not hidden; a bit outside the flags in the mask is ignored.
        (
            RowQuery {
                flags: Some((Attrs::READONLY | Attrs::HIDDEN | 1, Attrs::READONLY)),
                ..q()
            },
            &[],
        ),
        (
            RowQuery {
                flags: Some((Attrs::READONLY, Attrs::READONLY)),
                order: by(SortKey::Attr(Attr::Created), true),
                ..q()
            },
            &["empty", "src", "docs", "docs/sub"],
        ),
        // Entry 3, Docs.zip, has no creation time: only a range from the least time holds it.
        (
            RowQuery {
                created: Some((i64::MIN, 0)),
                ..q()
            },
            &["Docs.zip", "src/main.rs"],
        ),
        (
            RowQuery {
                owner: Some(1),
                order: by(SortKey::Attr(Attr::Accessed), false),
                ..q()
            },
            &["main.rs", "empty", "docs/sub/deep.rs", "README"],
        ),
        (
            RowQuery {
                accessed: Some((-100, 5)),
                order: by(SortKey::Attr(Attr::Owner), true),
                ..q()
            },
            &[
                "docs",
                "src",
                "docs/sub",
                "empty",
                "README",
                "docs/sub/deep.rs",
                "docs/a.txt",
            ],
        ),
        // Hidden and read-only, hidden, neither.
        (
            RowQuery {
                order: by(SortKey::Flags, true),
                ..q()
            },
            &[
                "docs",
                "empty",
                "src",
                "docs/sub",
                "main.rs",
                "docs/a.txt",
                "docs/sub/deep.rs",
                "src/lib.rs",
                "src/main.rs",
                "Docs.zip",
                "README",
                "docs/B.txt",
            ],
        ),
    ];
    for (segment_rows, block_rows) in [(1 << 20, 256), (4, 3), (1, 1), (7, 2)] {
        let base = sample_with(all, segment_rows, block_rows);
        for (query, rows) in &cases {
            for opt in configs() {
                for want_total in [true, false] {
                    let query = RowQuery {
                        want_total,
                        ..*query
                    };
                    let hits = base.query(&query, &opt).unwrap();
                    let got: Vec<String> =
                        hits.rows.iter().map(|&id| path_text(&base, id)).collect();
                    assert_eq!(got, *rows, "{query:?} {opt:?}");
                    let total = want_total.then_some(rows.len() as u64);
                    assert_eq!(hits.total, total, "{query:?} {opt:?}");
                }
            }
        }
    }
}

#[test]
fn an_empty_base_answers_with_nothing() {
    let base = Base::build(&[], &BuildOptions::default()).unwrap();
    for opt in configs() {
        for order in [
            by(SortKey::Tree, false),
            by(SortKey::Tree, true),
            by(SortKey::Name, false),
            by(SortKey::Name, true),
            by(SortKey::Attr(Attr::Size), true),
        ] {
            for text in [None, Some(&b"a"[..]), Some(&b"abcd"[..])] {
                let query = RowQuery { text, order, ..q() };
                assert_eq!(
                    base.query(&query, &opt),
                    Ok(RowHits {
                        total: Some(0),
                        rows: Vec::new()
                    }),
                    "{query:?} {opt:?}"
                );
            }
        }
        assert_eq!(
            base.query(
                &RowQuery {
                    scope: Some(1),
                    ..q()
                },
                &opt
            ),
            Err(QueryError::UnknownScope)
        );
    }
}

/// A generated tree: names from a small pool so that they repeat across folders, sizes
/// and times in clusters so that blocks have narrow ranges and filters cut through them.
struct Tree {
    names: Vec<String>,
    /// parent, folder flag, size, modified time
    meta: Vec<(u32, bool, u64, i64)>,
}

impl Tree {
    fn new(entries: usize, seed: u64) -> Tree {
        let mut s = seed;
        let mut next = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let stems = ["a", "ab", "Ab", "be", "e", "main", "x1", "zz", "eA.b"];
        let exts = ["", ".rs", ".RS", ".txt", ".e", "."];
        let mut names = Vec::new();
        let mut meta = Vec::new();
        let mut folders: Vec<u32> = Vec::new();
        let mut taken: HashSet<(u32, String)> = HashSet::new();
        while meta.len() < entries {
            let r = next();
            let parent = if folders.is_empty() || r % 5 == 0 {
                NO_PARENT
            } else {
                folders[(r >> 8) as usize % folders.len()]
            };
            let name = format!(
                "{}{}{}",
                stems[(r >> 16) as usize % stems.len()],
                (r >> 24) % 4,
                exts[(r >> 32) as usize % exts.len()]
            );
            if !taken.insert((parent, name.clone())) {
                continue;
            }
            let is_dir = (r >> 40) % 6 == 0;
            let size = match (r >> 44) % 8 {
                0 => 0,
                1 => u64::MAX - (r >> 60),
                2..=4 => 1_000_000 + ((r >> 48) % 300),
                _ => (r >> 48) % 50,
            };
            let modified = match (r >> 52) % 8 {
                0 => i64::MIN + (r >> 61) as i64,
                1 => i64::MAX - (r >> 61) as i64,
                2..=4 => 1_700_000_000 + ((r >> 56) % 200) as i64,
                _ => ((r >> 56) % 40) as i64 - 20,
            };
            if is_dir {
                folders.push(meta.len() as u32);
            }
            names.push(name);
            meta.push((parent, is_dir, if is_dir { 0 } else { size }, modified));
        }
        Tree { names, meta }
    }

    fn inputs(&self) -> Vec<EntryInput<'_>> {
        self.names
            .iter()
            .zip(&self.meta)
            .map(|(name, &(parent, is_dir, size, modified))| EntryInput {
                parent,
                name: name.as_bytes(),
                is_dir,
                size,
                modified,
            })
            .collect()
    }
}

/// Queries drawn from every combination of condition, order and window, and a quarter as many
/// again in order of a label: drawn after the others, whose draws they do not change.
fn generated_queries(base: &Base, count: usize, seed: u64) -> Vec<RowQuery<'static>> {
    let texts: [Option<&'static [u8]>; 9] = [
        None,
        None,
        Some(b"a"),
        Some(b"e"),
        Some(b"AB"),
        Some(b".rs"),
        Some(b"main"),
        Some(b"1."),
        Some(b"zz3"),
    ];
    let exts: [Option<&'static [u8]>; 6] =
        [None, None, None, Some(b"rs"), Some(b"TXT"), Some(b"e")];
    let sizes = [
        None,
        None,
        Some((0, 0)),
        Some((1, 49)),
        Some((10, 1_000_100)),
        Some((1_000_000, 1_000_299)),
        Some((1_000_150, u64::MAX)),
        Some((u64::MAX - 3, u64::MAX)),
    ];
    let times = [
        None,
        None,
        Some((i64::MIN, -1)),
        Some((-5, 5)),
        Some((0, 1_700_000_050)),
        Some((1_700_000_100, 1_700_000_199)),
        Some((1_700_000_150, i64::MAX)),
        Some((i64::MAX - 2, i64::MAX)),
    ];
    let keys = [
        SortKey::Tree,
        SortKey::Name,
        SortKey::Attr(Attr::Size),
        SortKey::Attr(Attr::Modified),
    ];
    let kinds = [Kind::Any, Kind::Any, Kind::Files, Kind::Folders];
    const NONE: &[&[u8]] = &[];
    let words: [&'static [&'static [u8]]; 6] =
        [NONE, NONE, NONE, &[b"a"], &[b"1", b"S"], &[b"main"]];
    let ext_sets = [
        None,
        None,
        None,
        Some(ExtSet {
            exts: &[b"rs", b"txt"],
            outside: false,
        }),
        Some(ExtSet {
            exts: &[b"RS", b"zzz"],
            outside: true,
        }),
        Some(ExtSet {
            exts: NONE,
            outside: true,
        }),
    ];
    let mut s = seed;
    let mut next = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    (0..count + count.div_ceil(4))
        .map(|i| {
            let r = next();
            let t = next();
            let u = next();
            let key = if i < count {
                keys[(r >> 56) as usize % keys.len()]
            } else {
                SortKey::Label(&LABELS)
            };
            RowQuery {
                text: texts[r as usize % texts.len()],
                ext: exts[(r >> 8) as usize % exts.len()],
                also: words[u as usize % words.len()],
                not: words[(u >> 8) as usize % words.len()],
                exts: ext_sets[(u >> 16) as usize % ext_sets.len()],
                scope: if (r >> 16) % 3 == 0 {
                    Some((r >> 20) as u32 % base.folders())
                } else {
                    None
                },
                kind: kinds[(r >> 40) as usize % kinds.len()],
                size: sizes[(r >> 44) as usize % sizes.len()],
                modified: times[(r >> 50) as usize % times.len()],
                order: by(key, (r >> 60) % 2 == 0),
                offset: [0, 0, 1, 3, 20, 500][t as usize % 6],
                limit: [0, 1, 5, 5, 30, 10_000][(t >> 8) as usize % 6],
                want_total: (t >> 16) % 3 != 0,
                fold: if (t >> 20) % 2 == 0 {
                    Fold::Case
                } else {
                    Fold::Bare
                },
                ..RowQuery::default()
            }
        })
        .collect()
}

/// The same tree order cut into more pieces: every query must answer exactly as before.
/// Pieces then start and end inside segments, spans start in the middle of pieces, and
/// mapping a tree index back to a row crosses leaves.
#[test]
fn an_order_map_cut_into_many_pieces_answers_the_same() {
    let tree = Tree::new(600, 0xD1B5_4A32_D192_ED03);
    for (segment_rows, every, leaf) in [(64usize, 1u32, 1usize), (200, 2, 2), (1 << 20, 3, 3)] {
        let whole = Base::build(&tree.inputs(), &cut(segment_rows, 8)).unwrap();
        let mut cut_up = Base::build(&tree.inputs(), &cut(segment_rows, 8)).unwrap();
        let mut pieces = Vec::new();
        for (s, seg) in cut_up.segments.iter().enumerate() {
            let mut a = 0;
            while a < seg.folders() {
                let b = (a + every).min(seg.folders());
                pieces.push(crate::tree::Piece {
                    pos: pos(s as u32, a),
                    len: b - a,
                    rows: seg.first_row.get(b as usize) - seg.first_row.get(a as usize),
                });
                a = b;
            }
        }
        cut_up.tree.order = crate::tree::OrderMap::new(pieces, leaf);
        assert_eq!(crate::check_base::validate_base(&cut_up), Ok(()));
        for query in generated_queries(&whole, testkit::scaled(300), 0x77) {
            let want = whole.query(&query, &RowOptions::default()).unwrap();
            for opt in configs() {
                let got = cut_up.query(&query, &opt).unwrap();
                assert_eq!(got, want, "{query:?} {opt:?}");
            }
        }
    }
}

/// A query's answer as paths, so that answers from two bases can be compared.
fn as_paths(
    base: &Base,
    hits: Result<RowHits, QueryError>,
) -> Result<(Option<u64>, Vec<String>), QueryError> {
    let hits = hits?;
    let paths = hits.rows.iter().map(|&id| path_text(base, id)).collect();
    Ok((hits.total, paths))
}

/// Dead rows: a third of the files of a generated tree are marked dead, and every
/// configuration must answer every query as a base built from the living entries alone.
#[test]
fn dead_rows_are_not_there_for_any_query() {
    for (entries, seed, segment_rows, block_rows, bitmap_rows) in [
        (400usize, 0x9E37_79B9_7F4A_7C15u64, 64usize, 8usize, 16usize),
        (900, 0xD1B5_4A32_D192_ED03, 200, 16, 64),
        (300, 0x2545_F491_4F6C_DD1D, 1 << 20, 256, 1),
    ] {
        let tree = Tree::new(entries, seed);
        let inputs = tree.inputs();
        let opt = BuildOptions {
            bitmap_rows,
            ..cut(segment_rows, block_rows)
        };
        let base = Arc::new(Base::build(&inputs, &opt).unwrap());
        // Each entry's path, so that a row can be found from its input.
        let path_of_input = |i: usize| {
            let mut parts = vec![inputs[i].name];
            let mut p = inputs[i].parent;
            while p != NO_PARENT {
                parts.push(inputs[p as usize].name);
                p = inputs[p as usize].parent;
            }
            parts.reverse();
            parts
                .iter()
                .map(|c| String::from_utf8_lossy(c).into_owned())
                .collect::<Vec<String>>()
                .join("/")
        };
        let mut row_of_path = std::collections::HashMap::new();
        for (s, seg) in base.segments.iter().enumerate() {
            for r in 0..seg.rows() {
                row_of_path.insert(path_text(&base, Hit::of(RowRef::Base(s as u32, r))), (s, r));
            }
        }
        let mut snap = Snapshot::new(base.clone());
        let mut kept: Vec<usize> = Vec::new();
        for (i, input) in inputs.iter().enumerate() {
            if !input.is_dir && ((i as u64 * 0x9E37_79B9) ^ seed).is_multiple_of(3) {
                let (s, r) = row_of_path[&path_of_input(i)];
                snap.kill(s, r);
            } else {
                kept.push(i);
            }
        }
        assert!(kept.len() < inputs.len());
        let mut new_index = vec![NO_PARENT; inputs.len()];
        for (n, &i) in kept.iter().enumerate() {
            new_index[i] = n as u32;
        }
        let living: Vec<EntryInput<'_>> = kept
            .iter()
            .map(|&i| EntryInput {
                parent: if inputs[i].parent == NO_PARENT {
                    NO_PARENT
                } else {
                    new_index[inputs[i].parent as usize]
                },
                ..inputs[i]
            })
            .collect();
        let fresh = Base::build(&living, &opt).unwrap();
        assert_eq!(fresh.folders(), base.folders(), "folder IDs are the same");
        for query in generated_queries(&base, testkit::scaled(400), seed ^ 0x5151) {
            let want = as_paths(&fresh, fresh.query(&query, &RowOptions::default()));
            for opt in configs() {
                let got = as_paths(&base, snap.query(&query, &opt));
                assert_eq!(got, want, "{query:?} {opt:?}");
            }
        }
    }
}

/// Every configuration against the plain path, on a tree large enough for every path to
/// be taken: several segments, many blocks, names that repeat, scopes of every size.
#[test]
fn every_switch_agrees_with_the_plain_path() {
    for (entries, seed, segment_rows, block_rows) in [
        (400usize, 0x9E37_79B9_7F4A_7C15u64, 64usize, 8usize),
        (900, 0xD1B5_4A32_D192_ED03, 200, 16),
        (150, 0x2545_F491_4F6C_DD1D, 1 << 20, 256),
    ] {
        let tree = Tree::new(entries, seed);
        let base = Base::build(&tree.inputs(), &cut(segment_rows, block_rows)).unwrap();
        assert_eq!(crate::check_base::validate_base(&base), Ok(()));
        let plain = RowOptions::all_off();
        for query in generated_queries(&base, testkit::scaled(700), seed ^ 0xABCD) {
            let want = base.query(&query, &plain).unwrap();
            for opt in configs() {
                let got = base.query(&query, &opt).unwrap();
                assert_eq!(got, want, "{query:?} {opt:?}");
            }
        }
    }
}

/// The configurations above change one switch at a time, which cannot show a fault that
/// needs two switches set together. This tries all of them on a small tree.
#[test]
fn every_combination_of_switches_agrees_with_the_plain_path() {
    let tree = Tree::new(160, 0x9E37_79B9_7F4A_7C15);
    let base = Base::build(&tree.inputs(), &cut(24, 5)).unwrap();
    assert_eq!(crate::check_base::validate_base(&base), Ok(()));
    let mut combinations = Vec::new();
    for names in [Options::default(), Options::all_off()] {
        for expand in [Expand::Rows, Expand::Lists, Expand::Auto] {
            for bits in 0..1u32 << 7 {
                // The hint matters only with the order map on.
                for (order_map, subtree_hint) in [(true, true), (true, false), (false, false)] {
                    combinations.push(RowOptions {
                        names,
                        expand,
                        scope_rows: bits & 1 != 0,
                        zone_maps: bits & 2 != 0,
                        early_exit: bits & 4 != 0,
                        top_k: bits & 8 != 0,
                        key_bounds: bits & 16 != 0,
                        direct_names: bits & 32 != 0,
                        block_decode: bits & 64 != 0,
                        order_map,
                        subtree_hint,
                        dead_counts: true,
                        run_names: true,
                        piece_steps: true,
                        delta_merge: true,
                        run_headers: true,
                        folder_table: bits & 1 == 0,
                        // Set with and without each of scope_rows and zone_maps.
                        folder_rows: (bits ^ bits >> 1) & 1 != 0,
                        // Set with and without each of zone_maps and key_bounds.
                        walk_lanes: (bits >> 1 ^ bits >> 4) & 1 == 0,
                    });
                }
            }
        }
    }
    assert_eq!(combinations.len(), 2304);
    let plain = RowOptions::all_off();
    // Sixty queries are few, so the seed is one whose queries include a total counted
    // through the lists under a scope that is tested row by row. A review showed that a
    // fault in that pair of switches got past every test that changed one switch at a time.
    for query in generated_queries(&base, 60, 0x3724_0361_6002_2AD7) {
        let want = base.query(&query, &plain).unwrap();
        for opt in &combinations {
            let got = base.query(&query, opt).unwrap();
            assert_eq!(got, want, "{query:?} {opt:?}");
        }
    }
}

/// The pieces that the switches choose between, each driven directly so that a test
/// fails in the piece that is wrong and not only in a query that happens to use it.
/// Base row handles as row numbers counted across segments, which for an unreorganised
/// base is tree order.
fn rows_in_order(base: &Base, hits: Vec<u64>) -> Vec<u32> {
    hits.into_iter()
        .map(|h| match Hit(h).row() {
            RowRef::Base(s, r) => {
                base.segments[..s as usize]
                    .iter()
                    .map(|g| g.rows())
                    .sum::<u32>()
                    + r
            }
            RowRef::Run(..) => panic!("a base has no runs"),
        })
        .collect()
}

fn run_for<'a>(base: &'a Base, opt: &'a RowOptions, order: Order) -> Exec<'a> {
    let layout = base.layout();
    let order_map = &layout.tree.order;
    Exec {
        base,
        view: View::of_base(base),
        layout,
        filter: Filter {
            kind: Kind::Any,
            ranges: [None; Attr::COUNT],
            flags: None,
        },
        order,
        opt,
        spans: order_map
            .ranges(0, order_map.folders())
            .filter_map(|r| layout.span(&r))
            .collect(),
        scope_ranges: None,
        stretch: None,
        scope_test: None,
        within: None,
        rank: None,
        visit: None,
        watch: None,
        plain: None,
        labels: None,
        by_name: OnceCell::new(),
        left: OnceCell::new(),
        hints: (0..base.segments.len()).map(|_| Cell::new(0)).collect(),
    }
}

#[test]
fn the_sink_keeps_the_window_whichever_way_rows_arrive() {
    // Keys 5, 3, 3, 9, 1 on rows 0..5: sorted by (key, row) that is rows 4, 1, 2, 0, 3.
    let offers = [(5u64, 0u64), (3, 1), (3, 2), (9, 3), (1, 4)];
    for (skip, limit, want) in [
        (0usize, 5usize, vec![4u64, 1, 2, 0, 3]),
        (0, 2, vec![4, 1]),
        (1, 2, vec![1, 2]),
        (2, 9, vec![2, 0, 3]),
        (5, 3, vec![]),
        (0, 0, vec![]),
    ] {
        for collect in [
            Collect::Best(Best::new(skip + limit)),
            Collect::Everything(Vec::new()),
        ] {
            let mut sink = Sink::<Wide>::new(collect, skip, limit, false);
            for &(key, row) in &offers {
                sink.offer(key, row as u128, row);
            }
            sink.count(2);
            assert_eq!(sink.seen, 7);
            assert!(!sink.done());
            assert_eq!(sink.finish(|w| w.2), want, "skip {skip} limit {limit}");
        }
    }
    // In arrival order the window is the rows after the skipped ones.
    let mut sink = Sink::<Wide>::new(Collect::Window(Vec::new()), 1, 2, true);
    for &(key, row) in &offers {
        assert_eq!(sink.done(), sink.seen >= 3);
        sink.offer(key, row as u128, row);
    }
    assert!(sink.done());
    assert_eq!(sink.finish(|w| w.2), vec![1, 2]);
}

#[test]
fn the_bound_is_the_worst_key_kept_once_the_window_is_decided() {
    let mut sink = Sink::<Wide>::new(Collect::Best(Best::new(3)), 1, 2, false);
    assert_eq!(sink.bound(), None);
    sink.offer(7, 0, 0);
    sink.offer(4, 1, 1);
    assert_eq!(sink.bound(), None, "two rows kept of three wanted");
    sink.offer(9, 2, 2);
    assert_eq!(sink.bound(), Some(9));
    sink.offer(8, 3, 3);
    assert_eq!(sink.bound(), Some(8));
    sink.offer(8, 4, 4);
    assert_eq!(
        sink.bound(),
        Some(8),
        "an equal key on a later row does not enter"
    );
    sink.offer(2, 5, 5);
    assert_eq!(sink.bound(), Some(7));
    assert!(sink.wants_rows());
    let nothing = Sink::<Wide>::new(Collect::Best(Best::new(0)), 0, 0, false);
    assert_eq!(nothing.bound(), None);
    assert!(!nothing.wants_rows());
}

/// A query stopped while it runs ends soon, whatever its order and its path: at the first
/// name it tests, and between one name or block and the next.
#[test]
fn a_stopped_query_ends_soon_in_every_order() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    let mut s = crate::space::tests::unchanged();
    s.count_folder_sizes();
    let names = s.name_count() as u64;
    for opt in configs() {
        for key in [
            SortKey::Tree,
            SortKey::Name,
            SortKey::Attr(Attr::Size),
            SortKey::Label(&LABELS),
        ] {
            for descending in [false, true] {
                let watch = Arc::new(QueryWatch::default());
                let tested = Arc::new(AtomicU64::new(0));
                let (w, n) = (watch.clone(), tested.clone());
                let matches = NameMatch::new(move |_| {
                    n.fetch_add(1, Relaxed);
                    w.stop();
                    true
                });
                let mut q = RowQuery {
                    matches: Some(&matches),
                    watch: Some(&watch),
                    order: Order { key, descending },
                    limit: usize::MAX,
                    want_total: true,
                    ..RowQuery::default()
                };
                s.query(&q, &opt).unwrap();
                s.query_tabs(&q, &[], &opt).unwrap();
                let tested = tested.load(Relaxed);
                // Threads already past the check test one more name each.
                assert!(
                    (1..=64).contains(&tested),
                    "{tested} of {names} {q:?} {opt:?}"
                );
                // With no name to test, between blocks.
                q.matches = None;
                q.size = Some((1, u64::MAX));
                let rows = s.query(&q, &opt).unwrap().rows.len();
                assert!(rows < 200, "{rows} {q:?} {opt:?}");
            }
        }
    }
}

#[test]
fn a_walk_visits_blocks_in_either_direction() {
    let base = Base::build(&sample(), &cut(4, 3)).unwrap();
    let opt = RowOptions::default();
    for backwards in [false, true] {
        let run = run_for(&base, &opt, by(SortKey::Tree, backwards));
        let mut sink = Sink::<Wide>::new(Collect::Window(Vec::new()), 0, 100, true);
        run.walk(&mut Names::All, backwards, &mut sink);
        let mut want: Vec<u32> = (0..12).collect();
        if backwards {
            want.reverse();
        }
        assert_eq!(sink.seen, 12);
        assert_eq!(rows_in_order(&base, sink.finish(|w| w.2)), want);
    }
    // A walk stops as soon as the window is full.
    let run = run_for(&base, &opt, by(SortKey::Tree, false));
    let mut sink = Sink::<Wide>::new(Collect::Window(Vec::new()), 2, 3, true);
    run.walk(&mut Names::All, false, &mut sink);
    assert!(sink.seen < 12, "saw {} rows", sink.seen);
    assert_eq!(rows_in_order(&base, sink.finish(|w| w.2)), vec![2, 3, 4]);
}

#[test]
fn expanding_a_name_gives_its_rows_in_every_segment() {
    let base = Base::build(&sample(), &cut(4, 3)).unwrap();
    let opt = RowOptions::default();
    // main.rs, name 7, is row 3 in the first segment and row 11 in the third.
    let mut run = run_for(&base, &opt, by(SortKey::Name, false));
    let mut sink = Sink::<Wide>::new(Collect::Window(Vec::new()), 0, 100, false);
    run.expand(7, &mut sink);
    assert_eq!(rows_in_order(&base, sink.finish(|w| w.2)), vec![3, 11]);
    // Cut to rows 4..12, only the second remains; cut to 4..11, none.
    // Segments hold rows 0..6, 6..10 and 10..12 in tree order.
    for (hi, want) in [(12u32, vec![11u32]), (11, vec![])] {
        run.spans = vec![
            Span {
                seg: 0,
                a: 4,
                b: 6,
                g: 4,
                place: 0,
                folder: 0,
            },
            Span {
                seg: 1,
                a: 0,
                b: 4,
                g: 6,
                place: 1,
                folder: 0,
            },
            Span {
                seg: 2,
                a: 0,
                b: hi - 10,
                g: 10,
                place: 3,
                folder: 0,
            },
        ];
        let mut sink = Sink::<Wide>::new(Collect::Window(Vec::new()), 0, 100, false);
        run.expand(7, &mut sink);
        assert_eq!(
            rows_in_order(&base, sink.finish(|w| w.2)),
            want,
            "rows 4..{hi}"
        );
    }
}

#[test]
fn the_name_conditions_are_tested_one_name_at_a_time_or_all_at_once() {
    let base = Base::build(&sample(), &cut(4, 3)).unwrap();
    let names = Options::default();
    let dict = base.names.dictionary();
    let main = Needle::new(b"MAIN", dict).unwrap();
    let s = Needle::new(b"s", dict).unwrap();
    let rs = base.names.extensions().find(b"rs");
    assert!(rs.is_some());
    let test = |needle, ext| NameTest {
        view: View::of_base(&base),
        needle,
        ext,
        more: None,
        opt: &names,
        watch: None,
    };
    assert!(!test(None, None).any());
    assert_eq!(test(None, None).all().0.len(), 11);
    assert_eq!(test(None, None).all().1, 12);
    // main.rs is name 7 and two entries carry it.
    assert_eq!(test(Some(&main), None).all(), (vec![7], 2));
    assert_eq!(test(Some(&main), rs).all(), (vec![7], 2));
    // deep.rs 2, lib.rs 6, main.rs 7.
    assert_eq!(test(None, rs).all(), (vec![2, 6, 7], 4));
    assert_eq!(test(Some(&s), rs).all(), (vec![2, 6, 7], 4));
    // docs 3, Docs.zip 4, src 9 and sub 10 hold an s too.
    assert_eq!(test(Some(&s), None).all(), (vec![2, 3, 4, 6, 7, 9, 10], 8));
    for t in [
        test(None, None),
        test(Some(&main), None),
        test(None, rs),
        test(Some(&s), rs),
        test(Some(&s), None),
    ] {
        let (ids, _) = t.all();
        let set = t.set(&ids);
        for id in 0..11u32 {
            assert_eq!(t.matches(id), ids.contains(&id), "name {id}");
            assert_eq!(set.contains(id), ids.contains(&id), "name {id}");
        }
        assert!(t.any() || ids.len() == 11);
    }
}

#[test]
fn direct_name_tests_give_way_to_a_set_when_the_budget_runs_out() {
    // Blocks of three rows, twelve rows: a budget of 12 or more is never used up.
    let base = Base::build(&sample(), &cut(4, 3)).unwrap();
    let opt = RowOptions::default();
    let s = Needle::new(b"s", base.names.dictionary()).unwrap();
    let test = NameTest {
        view: View::of_base(&base),
        needle: Some(&s),
        ext: None,
        more: None,
        opt: &opt.names,
        watch: None,
    };
    for left in [0usize, 1, 2, 3, 5, 11, 12, 100] {
        let mut names = Names::direct(test, left);
        let run = run_for(&base, &opt, by(SortKey::Tree, false));
        let mut sink = Sink::<Wide>::new(Collect::Window(Vec::new()), 0, 100, false);
        run.walk(&mut names, false, &mut sink);
        assert_eq!(
            rows_in_order(&base, sink.finish(|w| w.2)),
            vec![0, 1, 3, 5, 8, 9, 10, 11],
            "budget {left}"
        );
        assert_eq!(matches!(names, Names::Set(_)), left < 12, "budget {left}");
    }
}

/// Names tested one at a time through a shared reference, as run rows are, count against
/// the budget too, and once it runs out the scan answers. A refill gives a fresh budget
/// until then.
#[test]
fn names_tested_one_at_a_time_count_against_the_budget() {
    let base = Base::build(&sample(), &cut(4, 3)).unwrap();
    let opt = RowOptions::default();
    let s = Needle::new(b"s", base.names.dictionary()).unwrap();
    let test = NameTest {
        view: View::of_base(&base),
        needle: Some(&s),
        ext: None,
        more: None,
        opt: &opt.names,
        watch: None,
    };
    let ids = base.names.dictionary().names() as u32;
    assert!(ids > 4);
    let mut names = Names::direct(test, 3);
    let state = |n: &Names<'_>| match n {
        Names::Direct { left, found, .. } => (left.get(), found.get().is_some()),
        _ => unreachable!("still direct"),
    };
    assert_eq!(names.test(0), test.matches(0));
    assert_eq!(state(&names), (2, false));
    names.refill();
    assert_eq!(state(&names), (test.direct_budget(), false));
    let mut names = Names::direct(test, 2);
    for id in 0..ids {
        assert_eq!(names.test(id), test.matches(id), "name {id}");
    }
    assert_eq!(state(&names), (0, true));
    names.refill();
    assert_eq!(state(&names), (0, true), "a scanned bitmap stays");
}

#[test]
fn a_block_whose_header_misses_the_range_is_not_decoded() {
    // Sizes by block of 3 rows: [0, 1000, 0] [7, 1, 0] [10, 20, 0] [5, 8, 9].
    let base = Base::build(&sample(), &cut(1 << 20, 3)).unwrap();
    let on = RowOptions::default();
    let off = RowOptions {
        zone_maps: false,
        ..on
    };
    for opt in [&on, &off] {
        let mut run = run_for(&base, opt, by(SortKey::Tree, false));
        // 5..=9 misses block 0 by its header only if the header is read as a range:
        // its minimum 0 is below and its maximum 1000 is above.
        run.filter.ranges[Attr::Size.index()] = Some((5, 9));
        let mut sink = Sink::<Wide>::new(Collect::Window(Vec::new()), 0, 100, false);
        run.walk(&mut Names::All, false, &mut sink);
        assert_eq!(
            rows_in_order(&base, sink.finish(|w| w.2)),
            vec![3, 9, 10, 11]
        );
        // 5..=1000 holds all of block 3 and parts of the others.
        run.filter.ranges[Attr::Size.index()] = Some((5, 1000));
        let mut sink = Sink::<Wide>::new(Collect::Window(Vec::new()), 0, 100, false);
        run.walk(&mut Names::All, false, &mut sink);
        assert_eq!(
            rows_in_order(&base, sink.finish(|w| w.2)),
            vec![1, 3, 6, 7, 9, 10, 11]
        );
    }
}

#[test]
fn the_zone_estimate_counts_the_blocks_the_headers_leave_and_samples_them() {
    // Sizes by block of 3 rows: [0, 1000, 0] [7, 1, 0] [10, 20, 0] [5, 8, 9].
    let base = Base::build(&sample(), &cut(1 << 20, 3)).unwrap();
    let on = RowOptions::default();
    let estimate = |lo, hi| {
        let mut run = run_for(&base, &on, by(SortKey::Tree, false));
        run.filter.ranges[Attr::Size.index()] = Some((lo, hi));
        run.zone_estimate()
    };
    // Nothing reaches 2000: no block is left and nothing would be walked.
    assert_eq!(estimate(2000, u64::MAX).0, 0);
    // Every header overlaps 5..=9, and 4 of the 12 rows pass.
    let (rows, part) = estimate(5, 9);
    assert_eq!(rows, 12);
    assert!((part - 4.0 / 12.0).abs() < 1e-9, "{part}");
    // 2..=4 leaves blocks 0 to 2 and no row of them passes: the part is estimated below
    // one row in those seen.
    let (rows, part) = estimate(2, 4);
    assert_eq!(rows, 9);
    assert!(part > 0.0 && part < 1.0 / 9.0, "{part}");
}

#[test]
fn files_and_folders_from_the_folder_rows_are_those_the_flags_give() {
    let base = Base::build(&sample(), &cut(1 << 20, 3)).unwrap();
    let on = RowOptions::default();
    let off = RowOptions {
        folder_rows: false,
        ..on
    };
    for kind in [Kind::Files, Kind::Folders] {
        let mut got = Vec::new();
        for opt in [&on, &off] {
            let mut run = run_for(&base, opt, by(SortKey::Tree, false));
            run.filter.kind = kind;
            let mut sink = Sink::<Wide>::new(Collect::Window(Vec::new()), 0, 100, false);
            run.walk(&mut Names::All, false, &mut sink);
            got.push(rows_in_order(&base, sink.finish(|w| w.2)));
        }
        assert!(!got[0].is_empty());
        assert_eq!(got[0], got[1], "{kind:?}");
    }
}

#[test]
fn rows_tied_on_the_key_at_the_edge_of_the_window_are_kept_in_tree_order() {
    // Twelve files of the same size in four blocks, then one larger file.
    let names: Vec<String> = (0..13).map(|i| format!("f{i:02}")).collect();
    let entries: Vec<EntryInput<'_>> = names
        .iter()
        .enumerate()
        .map(|(i, name)| EntryInput {
            parent: NO_PARENT,
            name: name.as_bytes(),
            is_dir: false,
            size: if i == 12 { 9 } else { 5 },
            modified: 100 - i as i64,
        })
        .collect();
    let base = Base::build(&entries, &cut(1 << 20, 3)).unwrap();
    for opt in configs() {
        for (offset, limit) in [(0usize, 4usize), (2, 5), (0, 12), (11, 2)] {
            let ascending = RowQuery {
                order: by(SortKey::Attr(Attr::Size), false),
                offset,
                limit,
                ..RowQuery::default()
            };
            let hits = base.query(&ascending, &opt).unwrap();
            let slots: Vec<u32> = hits.rows.iter().map(|h| h.0 as u32).collect();
            let want: Vec<u32> = (0..13).skip(offset).take(limit).collect();
            assert_eq!(slots, want, "ascending {offset} {limit} {opt:?}");

            let descending = RowQuery {
                order: by(SortKey::Attr(Attr::Size), true),
                offset,
                limit,
                ..RowQuery::default()
            };
            let hits = base.query(&descending, &opt).unwrap();
            let slots: Vec<u32> = hits.rows.iter().map(|h| h.0 as u32).collect();
            let all: Vec<u32> = std::iter::once(12).chain(0..12).collect();
            let want: Vec<u32> = all.into_iter().skip(offset).take(limit).collect();
            assert_eq!(slots, want, "descending {offset} {limit} {opt:?}");
        }
    }
}

/// Every folder the writer holds, from the root down.
fn writer_folders(w: &crate::writer::Writer) -> Vec<(FolderId, FolderId, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![ROOT];
    while let Some(f) = stack.pop() {
        for (name, found) in w.children(f).expect("a living folder") {
            if let Some(child) = found.folder {
                out.push((child, f, name));
                stack.push(child);
            }
        }
    }
    out
}

/// Snapshots whose order map is cut into many pieces by folder moves and whose changes sit
/// in several runs: new files, new folders, removed files.
fn moved_and_changed(seed: u64) -> Vec<Arc<Snapshot>> {
    moved_and_changed_from(seed, false)
}

/// As `moved_and_changed`, with the lazy tables built first when `warm`, so that every
/// publish keeps them.
fn moved_and_changed_from(seed: u64, warm: bool) -> Vec<Arc<Snapshot>> {
    use crate::writer::{Writer, WriterOptions};
    let tree = Tree::new(900, seed);
    let base = Base::build(&tree.inputs(), &cut(64, 8)).unwrap();
    // Later batches are smaller, so with this ratio no run is merged into the one beneath.
    let wopt = WriterOptions {
        run_floor: 1,
        run_ratio: 1,
        ..WriterOptions::default()
    };
    let first = Snapshot::new(Arc::new(base));
    if warm {
        first.warm();
    }
    let mut w = Writer::new(&first, wopt);
    let mut s = seed;
    let mut next = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    let mut out = Vec::new();
    let mut count = 0u32;
    for (moves, puts, removes) in [(60usize, 400usize, 60usize), (20, 120, 20), (5, 30, 5)] {
        for _ in 0..moves {
            let all = writer_folders(&w);
            let (f, parent, name) = &all[next() as usize % all.len()];
            let to = all[next() as usize % all.len()].0;
            count += 1;
            let to_name = format!("{}m{count}", String::from_utf8_lossy(name));
            // A move into itself is refused, which is fine.
            let _ = w.rename(*parent, name, to, to_name.as_bytes());
            let _ = f;
        }
        let all = writer_folders(&w);
        for _ in 0..puts {
            let folder = if next() % 4 == 0 {
                ROOT
            } else {
                all[next() as usize % all.len()].0
            };
            count += 1;
            let r = next();
            let name = format!(
                "{}{count}{}",
                ["a", "e", "zz", "main"][r as usize % 4],
                ["", ".rs", ".txt"][(r >> 8) as usize % 3]
            );
            if r >> 20 & 7 == 0 {
                w.put_folder(folder, name.as_bytes(), (r >> 30) as i64 % 100)
                    .unwrap();
            } else {
                w.put_file(
                    folder,
                    name.as_bytes(),
                    (r >> 24) % 2_000_000,
                    (r >> 40) as i64 % 1000,
                )
                .unwrap();
            }
        }
        for _ in 0..removes {
            let all = writer_folders(&w);
            let (f, _, _) = &all[next() as usize % all.len()];
            let files: Vec<Vec<u8>> = w
                .children(*f)
                .unwrap()
                .into_iter()
                .filter(|(_, found)| found.folder.is_none())
                .map(|(name, _)| name)
                .collect();
            if !files.is_empty() {
                w.remove(*f, &files[next() as usize % files.len()]);
            }
        }
        out.push(w.publish().expect("the batch changed something"));
    }
    out
}

/// Tab totals in one pass are each total asked for on its own, on snapshots with moves,
/// new names, new folders and removed files, for every kind of query: `None` exactly for
/// the queries they do not answer, the same error for an invalid one.
#[test]
fn tab_totals_are_the_totals_asked_one_by_one() {
    const NONE: &[&[u8]] = &[];
    let sets = [
        ExtSet {
            exts: &[b"rs", b"txt"],
            outside: false,
        },
        ExtSet {
            exts: &[b"RS"],
            outside: false,
        },
        ExtSet {
            exts: &[b"rs", b"zzz"],
            outside: true,
        },
        ExtSet {
            exts: NONE,
            outside: true,
        },
        ExtSet {
            exts: NONE,
            outside: false,
        },
    ];
    let plain = RowOptions::all_off();
    let on = RowOptions::default();
    let mut snaps = moved_and_changed(0x7AB5_0000_0000_0001);
    let tree = Tree::new(900, 0x7AB5);
    let base = Base::build(&tree.inputs(), &cut(64, 8)).unwrap();
    snaps.insert(0, Arc::new(Snapshot::new(Arc::new(base))));
    let (mut answered, mut ranged) = (0, 0);
    for snap in &snaps {
        let generated = generated_queries(snap.view().base, 300, 0x7AB5);
        // Each query as generated, and with only the conditions the pass answers.
        let simplified = generated.iter().flat_map(|q| {
            let q = RowQuery {
                scope: None,
                exts: None,
                kind: Kind::Any,
                ..*q
            };
            [
                q,
                RowQuery {
                    size: None,
                    modified: None,
                    ..q
                },
            ]
        });
        for q in generated.clone().into_iter().chain(simplified) {
            let total = |kind: Kind, exts: Option<ExtSet<'static>>| {
                let one = RowQuery {
                    kind,
                    exts,
                    offset: 0,
                    limit: 0,
                    want_total: true,
                    ..q
                };
                snap.query(&one, &plain).map(|h| h.total.unwrap())
            };
            let got = snap.query_tabs(&q, &sets, &on);
            let all = total(q.kind, q.exts);
            let simple =
                q.scope.is_none_or(|f| f == ROOT) && q.exts.is_none() && q.kind == Kind::Any;
            match (got, all) {
                (Err(a), Err(b)) => assert_eq!(a, b, "{q:?}"),
                (Ok(None), Ok(_)) => assert!(!simple, "answers {q:?}"),
                (Ok(Some(t)), Ok(all)) => {
                    assert!(simple, "only simple queries: {q:?}");
                    answered += 1;
                    ranged += q.ranges().iter().any(Option::is_some) as usize;
                    assert_eq!(t.all, all, "{q:?}");
                    assert_eq!(t.folders, total(Kind::Folders, None).unwrap(), "{q:?}");
                    for (n, set) in sets.iter().enumerate() {
                        let files = total(Kind::Files, Some(*set)).unwrap();
                        assert_eq!(t.files[n], files, "set {n} of {q:?}");
                    }
                }
                (got, all) => panic!("{q:?}: {got:?} against {all:?}"),
            }
        }
    }
    assert!(answered > 500, "{answered} answered");
    assert!(ranged > 100, "{ranged} answered with a range");
    // With the folder table switched off, nothing is answered.
    let q = RowQuery {
        want_total: true,
        ..RowQuery::default()
    };
    assert_eq!(snaps[0].query_tabs(&q, &sets, &plain), Ok(None));
}

/// The type tabs' totals from the type-class tables are each total asked for on its own,
/// on snapshots with moves, new names, new folders and removed files, before and after
/// the tables are built; and once built, the tables answer the empty query and every
/// query of one or two bytes.
#[test]
fn type_class_tables_give_the_totals_asked_one_by_one() {
    use crate::classes::{key_of, CLASSES};
    let other: Vec<&[u8]> = CLASSES.concat();
    let mut sets: Vec<ExtSet<'_>> = CLASSES
        .iter()
        .map(|exts| ExtSet {
            exts,
            outside: false,
        })
        .collect();
    sets.push(ExtSet {
        exts: &other,
        outside: true,
    });
    let plain = RowOptions::all_off();
    let on = RowOptions::default();
    let mut from_tables = 0;
    for warm in [false, true] {
        let mut snaps = moved_and_changed_from(0x7C1A_0000_0000_0002, warm);
        let tree = Tree::new(900, 0x7C1A);
        let base = Snapshot::new(Arc::new(Base::build(&tree.inputs(), &cut(64, 8)).unwrap()));
        if warm {
            base.warm();
        }
        snaps.insert(0, Arc::new(base));
        for snap in &snaps {
            let generated = generated_queries(snap.view().base, 200, 0x7C1A);
            for q in generated.iter().map(|q| RowQuery {
                scope: None,
                exts: None,
                ext: None,
                also: &[],
                not: &[],
                kind: Kind::Any,
                size: None,
                modified: None,
                ..*q
            }) {
                let total = |kind: Kind, exts: Option<ExtSet<'_>>| {
                    let one = RowQuery {
                        kind,
                        exts,
                        offset: 0,
                        limit: 0,
                        want_total: true,
                        ..q
                    };
                    snap.query(&one, &plain).map(|h| h.total.unwrap())
                };
                let Ok(Some(t)) = snap.query_tabs(&q, &sets, &on) else {
                    // Invalid or attribute queries are left to the other tests.
                    continue;
                };
                let short = q.text.is_none_or(|text| {
                    Needle::with_fold(text, snap.view().base.names.dictionary(), q.fold)
                        .is_ok_and(|nd| key_of(nd.folded()).is_some())
                });
                if warm && short {
                    from_tables += 1;
                    let nd = q.text.map(|text| {
                        Needle::with_fold(text, snap.view().base.names.dictionary(), q.fold)
                            .unwrap()
                    });
                    assert!(
                        snap.view().class_counts(nd.as_ref(), &on.names).is_some(),
                        "the tables answer {q:?}"
                    );
                }
                assert_eq!(t.all, total(Kind::Any, None).unwrap(), "{q:?}");
                assert_eq!(t.folders, total(Kind::Folders, None).unwrap(), "{q:?}");
                for (n, set) in sets.iter().enumerate() {
                    let files = total(Kind::Files, Some(*set)).unwrap();
                    assert_eq!(t.files[n], files, "set {n} of {q:?}");
                }
            }
        }
    }
    assert!(from_tables > 200, "{from_tables} answered from the tables");
}

/// Queries on the optional attributes: refused by the one-pass totals exactly when `query`
/// refuses them, and otherwise the totals asked one by one, filtered or not.
#[test]
fn tab_totals_refuse_attribute_queries_as_query_does() {
    let sets = [
        ExtSet {
            exts: &[b"rs", b"txt"],
            outside: false,
        },
        ExtSet {
            exts: &[b"rs"],
            outside: true,
        },
    ];
    let plain = RowOptions::all_off();
    let on = RowOptions::default();
    let q = RowQuery {
        want_total: true,
        ..RowQuery::default()
    };
    let mut queries = vec![
        RowQuery {
            created: Some((i64::MIN, i64::MAX)),
            ..q
        },
        RowQuery {
            accessed: Some((0, i64::MAX)),
            ..q
        },
        RowQuery {
            owner: Some(0),
            ..q
        },
        RowQuery {
            flags: Some((Attrs::HIDDEN, 0)),
            ..q
        },
    ];
    for attr in [Attr::Created, Attr::Accessed, Attr::Owner] {
        queries.push(RowQuery {
            order: Order {
                key: SortKey::Attr(attr),
                descending: false,
            },
            ..q
        });
    }
    let mut answered = 0;
    for attrs in crate::base::tests::attr_sets() {
        let snap = Snapshot::new(Arc::new(sample_with(attrs, 4, 3)));
        for q in &queries {
            let got = snap.query_tabs(q, &sets, &on);
            let total = |kind: Kind, exts: Option<ExtSet<'_>>| {
                let one = RowQuery { kind, exts, ..*q };
                snap.query(&one, &plain).map(|h| h.total.unwrap())
            };
            match total(Kind::Any, None) {
                Err(e) => assert_eq!(got, Err(e), "{q:?} on {attrs:?}"),
                Ok(all) => {
                    answered += 1;
                    let t = got.unwrap().unwrap();
                    assert_eq!(t.all, all, "{q:?} on {attrs:?}");
                    assert_eq!(t.folders, total(Kind::Folders, None).unwrap());
                    for (n, set) in sets.iter().enumerate() {
                        let files = total(Kind::Files, Some(*set)).unwrap();
                        assert_eq!(t.files[n], files, "set {n} of {q:?} on {attrs:?}");
                    }
                }
            }
        }
    }
    assert!(answered > 0);
}

/// Run rows merged into a walk in tree order piece by piece answer exactly as when every
/// place is built and sorted first, and a short window opens only the pieces it reaches.
#[test]
fn run_rows_are_merged_into_tree_order_piece_by_piece() {
    let snaps = moved_and_changed(0x9E37_79B9_7F4A_7C15);
    let last = snaps.last().unwrap();
    assert!(last.view().runs.len() >= 2, "several runs");
    let pieces = last.view().layout().tree.order.pieces();
    assert!(pieces >= 100, "many pieces: {pieces}");
    let on = RowOptions::default();
    let sorted = RowOptions {
        delta_merge: false,
        ..on
    };
    let plain = RowOptions::all_off();
    let base = &last.view().base;
    for snap in &snaps {
        for query in generated_queries(base, 400, 0x5EED) {
            let want = snap.query(&query, &plain);
            assert_eq!(snap.query(&query, &on), want, "{query:?}");
            assert_eq!(snap.query(&query, &sorted), want, "{query:?}");
        }
        let mut scopes: Vec<Option<FolderId>> = vec![None];
        scopes.extend(
            (0..snap.view().layout().tree.dir.ids())
                .filter(|&f| snap.view().layout().tree.dir.get(f).is_some())
                .map(Some),
        );
        for scope in scopes {
            for descending in [false, true] {
                for (offset, limit, want_total) in [
                    (0, 3, false),
                    (0, 3, true),
                    (7, 10_000, true),
                    (40, 5, false),
                ] {
                    let query = RowQuery {
                        scope,
                        order: by(SortKey::Tree, descending),
                        offset,
                        limit,
                        want_total,
                        ..RowQuery::default()
                    };
                    let want = snap.query(&query, &plain);
                    assert_eq!(snap.query(&query, &on), want, "{query:?}");
                    assert_eq!(snap.query(&query, &sorted), want, "{query:?}");
                }
            }
        }
    }
    // A short window from either end opens only the pieces up to the one holding its last
    // row. No run row has the extension, so a merge that opened pieces ahead of the walk
    // looking for one would open them all.
    let view = last.view();
    let order = &view.layout().tree.order;
    let all: Vec<PosRange> = order.ranges(0, order.folders()).collect();
    for descending in [false, true] {
        let query = RowQuery {
            ext: Some(b"e"),
            order: by(SortKey::Tree, descending),
            limit: 3,
            ..RowQuery::default()
        };
        let walk = RowOptions {
            expand: Expand::Rows,
            ..on
        };
        OPENED.with(|n| n.set(0));
        let hits = last.query(&query, &walk).unwrap();
        let opened = OPENED.with(|n| n.get());
        assert_eq!(hits.rows.len(), 3);
        let folder = match hits.rows[2].row() {
            RowRef::Base(s, r) => pos(s, view.base.segments[s as usize].folder_of_row(r) as u32),
            RowRef::Run(k, i) => view.runs[k as usize].0.parent[i as usize],
        };
        let at = order.locate(folder).unwrap().place;
        let reached = all
            .iter()
            .filter(|r| {
                if descending {
                    r.place + r.len as u64 > at
                } else {
                    r.place <= at
                }
            })
            .count();
        assert!(opened >= 1, "the walk merged run rows in");
        assert!(
            opened <= reached,
            "{opened} pieces opened, {reached} reached"
        );
        assert!(reached < pieces, "the window ends before the last piece");
    }
}

/// Run rows kept by key answer the same whether each block of a run is judged by its
/// header or every row is tested, and the headers spare the rows they should.
#[test]
fn run_blocks_are_passed_over_by_their_headers() {
    let snaps = moved_and_changed(0x2545_F491_4F6C_DD1D);
    let on = RowOptions {
        expand: Expand::Rows,
        ..RowOptions::default()
    };
    let off = RowOptions {
        run_headers: false,
        ..on
    };
    let plain = RowOptions::all_off();
    let last = snaps.last().unwrap();
    let view = last.view();
    let run_rows: usize = view.runs.iter().map(|(r, _)| r.len() as usize).sum();
    assert!(
        view.runs.iter().all(|(r, _)| r.blocks.len() > 1),
        "every run has several blocks"
    );
    for snap in &snaps {
        for query in generated_queries(view.base, 400, 0x4EAD) {
            let want = snap.query(&query, &plain);
            assert_eq!(snap.query(&query, &on), want, "{query:?}");
            assert_eq!(snap.query(&query, &off), want, "{query:?}");
        }
    }
    // `rows::run` itself: sorted by size, `Snapshot::query` ranks folders by their totals,
    // a second pass over the run rows (`sizes::query`).
    let tested = |query: &RowQuery<'_>, opt: &RowOptions| {
        TESTED.with(|n| n.set(0));
        let got = last.query_own_sizes(query, opt);
        assert_eq!(got, last.query_own_sizes(query, &plain), "{query:?}");
        TESTED.with(|n| n.get())
    };
    // The largest and the smallest few, with and without the total: blocks best first, and
    // a block that cannot reach the window is passed over, or only counted for a total.
    for key in [SortKey::Attr(Attr::Size), SortKey::Attr(Attr::Modified)] {
        for descending in [false, true] {
            for want_total in [false, true] {
                // Files only, so that a total has to be counted.
                let query = RowQuery {
                    kind: Kind::Files,
                    order: by(key, descending),
                    limit: 3,
                    want_total,
                    ..RowQuery::default()
                };
                let (with, without) = (tested(&query, &on), tested(&query, &off));
                assert_eq!(without, run_rows, "{query:?}");
                if want_total {
                    assert_eq!(with, run_rows, "every row is counted: {query:?}");
                } else if key == SortKey::Attr(Attr::Size) && !descending {
                    // The smallest sizes tie at the folders' zero, which a block's header
                    // cannot rule out: only correctness is asked of it.
                } else {
                    assert!(
                        with * 2 < without,
                        "{with} run rows tested against {without}: {query:?}"
                    );
                }
            }
        }
    }
    // A range no run row reaches is answered from the headers alone; one that holds every
    // run row drops its test.
    let largest = view
        .runs
        .iter()
        .flat_map(|(r, _)| r.size.iter().copied())
        .max()
        .unwrap();
    for (size, none) in [((largest + 1, u64::MAX), true), ((0, u64::MAX), false)] {
        let query = RowQuery {
            size: Some(size),
            order: by(SortKey::Attr(Attr::Size), false),
            limit: 5,
            want_total: true,
            ..RowQuery::default()
        };
        let (with, without) = (tested(&query, &on), tested(&query, &off));
        assert_eq!(without, run_rows, "{query:?}");
        assert_eq!(with, if none { 0 } else { run_rows }, "{query:?}");
    }
}
