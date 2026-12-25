//! What a search finds: words, patterns, `in:`, attributes and windows of rows.

use super::support::*;
use crate::handle::known_times;
use crate::*;
use index_core::{
    Attrs, BuildOptions, Order, QueryError, RowOptions, RowQuery, MAX_NEEDLE, NO_PARENT,
};
use std::collections::BTreeSet;

/// Every query over a generated tree in every order against `naive`: rows, counts, the type
/// tabs' counts and windows. A test a seed, so that they run side by side.
fn agrees_with_reference(seed: u64) {
    let queries = [
        "a",
        "ab",
        "b a",
        "a !b",
        "ab ba",
        "A c",
        "ext:rs",
        "*.txt a",
        "file: b",
        "folder:",
        "size:<100",
        "size:1000..2000 a",
        "c !a !b",
        "\"b c\"",
        "in:/r",
        "zzz",
        "",
        "type:code",
        "type:doc a",
        "type:other !a",
        "type:folder b",
        "file: type:folder",
        "folder: type:image",
        "type:image a b",
        "type:other",
        "type:app",
        "tp:app a !b",
        "a a",
        "!c",
        "b !b",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        // Folder words.
        "a/b",
        "ab/",
        "a/b/c",
        "A/ b",
        "a/*.rs",
        "\"b c\"/a",
        "b/a !c",
        "a/ folder:",
        "type:code a/",
        "ba/ab/ a",
        "r/a",
        "zzz/a",
        "a/b b/a",
        "size:<100 c/",
        // `in:` with folder names.
        "in:a",
        "in:AB",
        "in:ab x",
        "in:a/b",
        "in:a/a",
        "in:a/a/a",
        "in:a/b/a",
        "in:a/a/b",
        "in:b/a/b a",
        "in:a b/",
        "in:a/ type:code",
        "in:ab folder:",
        "in:r",
        "in:r/a",
        "in:\"b c\"",
        "in:zzz",
        "in:a size:<100",
        // Patterns.
        "a*",
        "*.rs",
        "*b*.TXT",
        "a?",
        "?b c*",
        "case:A",
        "case:a b",
        "case:B* !a",
        "ww:a",
        "ww:ab",
        "ww:\"b c\"",
        "startwith:b",
        "endwith:.rs",
        "startwith:endwith:a",
        "case:ww:A",
        "!*.txt",
        "!ww:a b",
        "!case:A",
        "regex:^a+$",
        "regex:b.c",
        "regex:\"a b\"",
        "regex:[ab]{3}",
        "regex:^(a|b)",
        "case:regex:^A",
        "!regex:a",
        "a/b*",
        "a/*",
        "b/case:a",
        "ab/ startwith:a",
        "a* type:code",
        "folder: *a",
        "in:a ww:b",
        // OR and groups.
        "a|b",
        "ab|ba c",
        "<a b>|c",
        "<a !b>|\"b c\"",
        "!<a|b>",
        "*.rs|*.md",
        "ext:rs|ab",
        "case:A|b c",
        "<a|b> <c|ab>",
        "a|regex:^b",
        "!a|!b",
        "<a <b|c>>|ba",
        "a | b",
        "type:code a|b",
        "ab/ a|c",
        "folder: <b|c> !a",
    ];
    let es = tree(seed, 600);
    let engine = engine_of(&es);
    // A scope on a real folder too.
    let some_dir = (1..es.len()).find(|&i| es[i].is_dir).unwrap();
    let scoped = format!("in:\"{}\" a", path_in(&es, some_dir).display());
    let scoped_chain = format!("in:\"{}\" b/", path_in(&es, some_dir).display());
    // `path:` patterns, written with this system's separator.
    let s = std::path::MAIN_SEPARATOR;
    let sx = if s == '\\' { "\\\\" } else { "/" };
    let paths = [
        format!("path:r{s}a"),
        format!("path:*{s}r{s}*{s}b*"),
        format!("path:*a{s}b*"),
        format!("path:regex:{sx}r{sx}a"),
        "!path:a".to_string(),
        format!("path:case:A{s}"),
        "path:ww:a".to_string(),
        "path:endwith:.rs".to_string(),
        format!("path:startwith:{}", path_in(&es, some_dir).display()),
        format!("a path:b{s}"),
        format!("path:a{s} b/"),
        "folder: path:*a*".to_string(),
        "path:regex:\"a b\"".to_string(),
        format!("path:*{s}a* !path:b{s}"),
        format!("path:regex:a.*{sx}c"),
        "path:*".to_string(),
        // `/` also separates on Windows.
        "path:*/r/*".to_string(),
        "path:regex:/r[/]a".to_string(),
        // The end of the name found by the scan, and folders no name can finish.
        format!("path:*{s}r{s}*a"),
        format!("path:*a{s}*b !path:*{s}c?"),
        format!("path:regex:{sx}r{sx}[^{sx}]*$"),
    ];
    for text in queries
        .iter()
        .map(|s| s.to_string())
        .chain([scoped, scoped_chain])
        .chain(paths)
    {
        // The reference does not know of the order, so it is asked once for all four.
        let query = engine
            .search(&text, Sort::default())
            .unwrap()
            .query()
            .clone();
        let want = naive(&es, &query);
        let mut untyped = query.clone();
        untyped.file_type = None;
        let base = naive(&es, &untyped).len() as u64;
        let typed = FileType::ALL.map(|t| {
            let mut typed = untyped.clone();
            typed.file_type = Some(t);
            (t, naive(&es, &typed).len() as u64)
        });
        for by in [SortBy::Name, SortBy::Path, SortBy::Size, SortBy::Modified] {
            let sort = Sort {
                by,
                descending: by == SortBy::Size,
            };
            let h = engine.search(&text, sort).unwrap();
            assert_eq!(h.query(), &query, "the order is no part of {text:?}");
            let got: Vec<Row> = h.rows(0, 100_000);
            let set: BTreeSet<PathBuf> = got.iter().map(|r| r.path.clone()).collect();
            assert_eq!(set, want, "seed {seed} query {text:?} {sort:?}");
            assert_eq!(set.len(), got.len(), "no duplicates");
            assert_eq!(h.count(), want.len() as u64, "count of {text:?}");
            let tc = h.type_counts();
            assert_eq!(
                tc,
                h.with_apps(h.type_counts_by_tab()),
                "one pass against each tab: {text:?}"
            );
            assert_eq!(tc.all, base, "type counts of {text:?}");
            if let Some(t) = h.query().file_type {
                assert_eq!(tc.get(t), want.len() as u64, "tab count of {text:?}");
            }
            for (t, n) in typed {
                assert_eq!(tc.get(t), n, "{t:?} count of {text:?}");
            }
            // Windows tile the whole list.
            let mut tiled = Vec::new();
            let mut at = 0;
            loop {
                let w = h.rows(at, 7);
                if w.is_empty() {
                    break;
                }
                at += w.len();
                tiled.extend(w);
            }
            assert_eq!(tiled, got, "windows of {text:?}");
            match by {
                SortBy::Size => assert!(got.windows(2).all(|w| w[0].size >= w[1].size)),
                SortBy::Modified => {
                    assert!(got.windows(2).all(|w| w[0].modified <= w[1].modified))
                }
                _ => {}
            }
        }
    }
}

#[test]
fn agrees_with_reference_seed_1() {
    agrees_with_reference(1);
}

#[test]
fn agrees_with_reference_seed_7() {
    agrees_with_reference(7);
}

#[test]
fn agrees_with_reference_seed_42() {
    agrees_with_reference(42);
}

#[test]
fn agrees_with_reference_seed_99() {
    agrees_with_reference(99);
}

#[test]
fn missing_scope_and_no_index_give_nothing() {
    let engine = Engine::new(vec![]);
    let h = engine.search("a", Sort::default()).unwrap();
    assert!(h.rows(0, 10).is_empty());
    assert_eq!(h.count(), 0);
    let es = tree(3, 50);
    let engine = engine_of(&es);
    let h = engine.search("in:/nowhere a", Sort::default()).unwrap();
    assert!(h.rows(0, 10).is_empty());
    assert_eq!(h.count(), 0);
}

#[test]
#[cfg(unix)]
fn a_folder_is_looked_for_by_the_reader_and_found_through_a_link() {
    let dir = testkit::TempDir::new();
    std::fs::create_dir_all(dir.join("real")).unwrap();
    std::fs::write(dir.join("real/a.txt"), b"").unwrap();
    std::os::unix::fs::symlink(dir.join("real"), dir.join("link")).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let engine = Engine::new(vec![dir.join("real")]);
    engine.index_now();
    for name in ["real", "link"] {
        let q = format!("in:{} a", dir.join(name).display());
        let h = engine.search(&q, Sort::default()).unwrap();
        assert!(h.memo.scope.get().is_none(), "nothing is looked for yet");
        assert_eq!(h.rows(0, 10).len(), 1, "{name}");
    }
}

#[test]
fn stages_are_searchable_before_the_writer() {
    let es = tree(5, 200);
    let mut first = index_core::FirstIndex::new();
    let engine = Engine::new(vec![PathBuf::from("/r")]);
    let mut ids = vec![index_core::ROOT; es.len()];
    for (i, e) in es.iter().enumerate() {
        let parent = if e.parent == NO_PARENT {
            index_core::ROOT
        } else {
            ids[e.parent as usize]
        };
        if e.is_dir {
            ids[i] = first.add_folder(parent, &e.name, e.modified).unwrap();
        } else {
            first.add_file(parent, &e.name, e.size, e.modified).unwrap();
        }
        if i == 100 {
            engine.show_stage(first.snapshot(&BuildOptions::default()).unwrap());
            let q = parse("a", 0).unwrap();
            let want = naive(&es[..=100], &q).len() as u64;
            assert_eq!(engine.search("a", Sort::default()).unwrap().count(), want);
        }
    }
    let g = engine.generation();
    drop(engine.install_snapshot(
        first.snapshot(&BuildOptions::default()).unwrap(),
        Default::default(),
    ));
    assert_ne!(engine.generation(), g);
    let q = parse("a", 0).unwrap();
    assert_eq!(
        engine.search("a", Sort::default()).unwrap().count(),
        naive(&es, &q).len() as u64
    );
}

/// Search answers during a first walk large enough to have stages (more than 65,536 entries).
/// Needs a big folder, so it runs only on request: `cargo test -p engine -- --ignored`.
#[test]
#[ignore]
fn search_answers_during_a_large_first_walk() {
    let engine = Engine::new(vec![PathBuf::from("/usr")]);
    let e = engine.clone();
    let t = std::thread::spawn(move || e.index_now());
    let mut seen = false;
    while !t.is_finished() {
        if matches!(engine.status(), Status::Indexing { .. })
            && engine.search("", Sort::default()).unwrap().count() > 0
        {
            seen = true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    t.join().unwrap();
    assert!(seen, "rows were searchable while the walk ran");
    engine.shutdown();
}

#[test]
fn words_and_orders_on_attributes_not_kept_are_refused() {
    let es = tree(5, 200);
    let engine = engine_of(&es);
    let snap = engine.pin().unwrap();
    assert_eq!(snap.attrs(), AttrSet::EMPTY);
    let cases = [
        ("a dc:2024", SortBy::Name, AttrSet::CREATED, "created time"),
        ("da:7d", SortBy::Size, AttrSet::ACCESSED, "accessed time"),
        ("owner:root b", SortBy::Path, AttrSet::OWNER, "owner"),
        ("owner:0", SortBy::Name, AttrSet::OWNER, "owner"),
        ("attrib:-h", SortBy::Modified, AttrSet::FLAGS, "hidden"),
        ("a", SortBy::Created, AttrSet::CREATED, "created time"),
        ("", SortBy::Accessed, AttrSet::ACCESSED, "accessed time"),
        ("file:", SortBy::Owner, AttrSet::OWNER, "owner"),
        ("a", SortBy::Marks, AttrSet::FLAGS, "hidden"),
        // The first missing attribute is named.
        (
            "attrib:h owner:0",
            SortBy::Created,
            AttrSet::CREATED,
            "created",
        ),
        (
            "attrib:h da:2024",
            SortBy::Name,
            AttrSet::ACCESSED,
            "accessed",
        ),
    ];
    for (text, by, attr, named) in cases {
        for descending in [false, true] {
            let sort = Sort { by, descending };
            let h = engine.search(text, sort).unwrap();
            let refused = h.refused();
            assert_eq!(
                refused,
                Some(NotIndexed::Attribute(attr)),
                "{text:?} {sort:?}"
            );
            let message = refused.unwrap().to_string();
            assert!(message.contains(named), "{message}");
            assert!(message.contains("not indexed"), "{message}");
            assert!(h.rows(0, 10).is_empty(), "{text:?}");
            assert_eq!(h.count(), 0, "{text:?}");
            assert_eq!(h.type_counts(), TypeCounts::default(), "{text:?}");
            // The core refuses the same query with the same attribute.
            let q = h.query();
            let mut rq = RowQuery::default();
            rq.created = q.created;
            rq.accessed = q.accessed;
            rq.owner = q.owner.as_ref().map(|_| 0);
            rq.flags = q.flags.map(|f| (f.mask, f.want));
            rq.order = Order {
                key: by.key(),
                descending,
            };
            rq.limit = 10;
            assert_eq!(
                snap.query(&rq, &RowOptions::default()),
                Err(QueryError::NotIndexed(attr)),
                "{text:?} {sort:?}"
            );
        }
    }
    // With the attributes kept, the same words and orders are answered, by the core too.
    let kept = engine_kept(&es, all_attrs());
    let kept_snap = kept.pin().unwrap();
    for (text, by, attr, _) in cases {
        for descending in [false, true] {
            let sort = Sort { by, descending };
            let h = kept.search(text, sort).unwrap();
            assert_eq!(h.refused(), None, "{text:?} {sort:?}");
            // Kept alone, the attribute named is enough for the words that need only it.
            let alone = engine_kept(&es, attr);
            let needs = h.query().needs().union(by.needs());
            let refused = alone.search(text, sort).unwrap().refused();
            assert_eq!(refused.is_none(), needs == attr, "{text:?} {sort:?}");
            let q = h.query();
            let mut rq = RowQuery::default();
            rq.created = q.created;
            rq.accessed = q.accessed;
            rq.owner = q.owner.as_ref().map(|_| 0);
            rq.flags = q.flags.map(|f| (f.mask, f.want));
            rq.order = Order {
                key: by.key(),
                descending,
            };
            rq.limit = 10;
            assert!(
                kept_snap.query(&rq, &RowOptions::default()).is_ok(),
                "{text:?} {sort:?}"
            );
        }
    }
    // Every other word and order is answered as before.
    for by in [
        SortBy::Name,
        SortBy::Path,
        SortBy::Size,
        SortBy::Modified,
        SortBy::Type,
        SortBy::Extension,
    ] {
        let h = engine.search(
            "a size:<4000 dm:..2024",
            Sort {
                by,
                descending: false,
            },
        );
        assert_eq!(h.unwrap().refused(), None, "{by:?}");
    }
    // With nothing indexed there is nothing to refuse, and nothing is answered.
    let empty = Engine::new(vec![]);
    let h = empty.search("dc:2024", Sort::default()).unwrap();
    assert_eq!((h.refused(), h.count()), (None, 0));
}

/// Words on the kept attributes find exactly the entries whose values hold, and orders on
/// them sort by those values.
#[test]
fn words_and_orders_on_kept_attributes_are_answered() {
    let es = tree(8, 160);
    let engine = engine_kept(&es, all_attrs());
    let found = |text: &str| -> BTreeSet<PathBuf> {
        let h = engine.search(text, Sort::default()).unwrap();
        assert_eq!(h.refused(), None, "{text}");
        h.rows(0, 10_000).into_iter().map(|r| r.path).collect()
    };
    let want = |keep: &dyn Fn(&Attrs) -> bool| -> BTreeSet<PathBuf> {
        (0..es.len())
            .filter(|&i| keep(&extra_of(i)))
            .map(|i| path_in(&es, i))
            .collect()
    };
    assert_eq!(found("attrib:h"), want(&|x| x.flags & Attrs::HIDDEN != 0));
    assert_eq!(
        found("attrib:r-h"),
        want(&|x| x.flags & (Attrs::HIDDEN | Attrs::READONLY) == Attrs::READONLY)
    );
    assert_eq!(found("owner:1"), want(&|x| x.owner == 1));
    // Times far in the past: 1970-01-01, the first hour.
    let span = |lo: i64, hi: i64| move |t: i64| t != Attrs::UNKNOWN_TIME && lo <= t && t <= hi;
    let on_1970 = span(0, 86_399);
    assert_eq!(found("dc:1970-01-01"), want(&|x| on_1970(x.created)));
    assert_eq!(found("da:1970-01-01"), want(&|x| on_1970(x.accessed)));
    assert!(!found("dc:1970-01-01").is_empty());
    for (by, value) in [
        (
            SortBy::Created,
            &(|x: &Attrs| x.created as i128) as &dyn Fn(&Attrs) -> i128,
        ),
        (SortBy::Accessed, &|x: &Attrs| x.accessed as i128),
        (SortBy::Owner, &|x: &Attrs| x.owner as i128),
        (SortBy::Marks, &|x: &Attrs| {
            (x.flags & Attrs::FLAG_BITS) as i128
        }),
    ] {
        let rows = engine
            .search(
                "",
                Sort {
                    by,
                    descending: false,
                },
            )
            .unwrap()
            .rows(0, 10_000);
        let by_path: std::collections::HashMap<PathBuf, usize> =
            (0..es.len()).map(|i| (path_in(&es, i), i)).collect();
        let values: Vec<i128> = rows
            .iter()
            .map(|r| value(&extra_of(by_path[&r.path])))
            .collect();
        assert!(values.windows(2).all(|w| w[0] <= w[1]), "{by:?}");
    }
}

/// Rows sorted by type or extension are in the order of what they show, ignoring ASCII case,
/// and rows that show the same are in path order either way.
#[test]
fn rows_sorted_by_type_or_extension_are_in_the_order_shown() {
    let mut es = tree(21, 400);
    // Names without a dot, with one that ends them, past ASCII and in the case of a label, and
    // folders that look like files.
    for (name, is_dir) in [
        ("a.rs", true),
        ("a.zip", false),
        ("b.zip", true),
        ("b.ZIP", false),
        ("c.folder", false),
        ("d.File", false),
        ("e.\u{e9}t\u{e9}", false),
        ("f.\u{c9}T\u{c9}", false),
        ("g.", false),
        (".hidden", false),
        ("h.h", false),
        ("i.CC", false),
    ] {
        es.push(E {
            parent: 0,
            name: name.into(),
            is_dir,
            size: 1,
            modified: 1,
        });
    }
    let engine = engine_of(&es);
    let shown = |by, r: &Row| match by {
        SortBy::Type => r.type_label().to_ascii_lowercase(),
        _ => r.ext.clone(),
    };
    for text in ["", "a", "file: b", "in:/r e"] {
        let rows = |by, descending| {
            let h = engine.search(text, Sort { by, descending }).unwrap();
            h.rows(0, 10_000)
        };
        let paths = rows(SortBy::Path, false);
        for by in [SortBy::Type, SortBy::Extension] {
            for descending in [false, true] {
                // A stable sort: ties stay in path order.
                let mut want = paths.clone();
                want.sort_by(|a, b| {
                    let c = shown(by, a).cmp(&shown(by, b));
                    if descending {
                        c.reverse()
                    } else {
                        c
                    }
                });
                assert!(want.len() > 3, "{text:?}");
                assert_eq!(rows(by, descending), want, "{text:?} {by:?} {descending}");
            }
        }
    }
}

#[test]
fn only_the_optional_orders_need_an_attribute() {
    for (by, needs) in [
        (SortBy::Name, AttrSet::EMPTY),
        (SortBy::Path, AttrSet::EMPTY),
        (SortBy::Size, AttrSet::EMPTY),
        (SortBy::Modified, AttrSet::EMPTY),
        (SortBy::Created, AttrSet::CREATED),
        (SortBy::Accessed, AttrSet::ACCESSED),
        (SortBy::Owner, AttrSet::OWNER),
        (SortBy::Type, AttrSet::EMPTY),
        (SortBy::Extension, AttrSet::EMPTY),
        (SortBy::Marks, AttrSet::FLAGS),
    ] {
        assert_eq!(by.needs(), needs, "{by:?}");
    }
}

#[test]
fn no_date_range_holds_an_unknown_time() {
    let unknown = Attrs::UNKNOWN_TIME;
    let holds = |r: Option<(i64, i64)>, t: i64| r.is_some_and(|(lo, hi)| lo <= t && t <= hi);
    for text in [
        "dc:<2020",
        "dc:..2024",
        "dc:<=1970",
        "dc:2024",
        "dc:7d",
        "dc:today",
    ] {
        let created = parse(text, 1_733_313_600).unwrap().created;
        assert_eq!(known_times(created).map(|r| r.1), created.map(|r| r.1));
        assert!(!holds(known_times(created), unknown), "{text}");
        assert!(holds(known_times(created), created.unwrap().1), "{text}");
    }
    assert_eq!(known_times(None), None);
    assert_eq!(
        known_times(Some((i64::MIN, i64::MIN))),
        Some((i64::MIN + 1, i64::MIN)),
        "an empty range then, which nothing is in"
    );
}

#[test]
fn search_ignores_case_and_accents_unless_asked() {
    let names = [
        "École.txt",
        "ecole.md",
        "RÉSUMÉ.pdf",
        "résumé.doc",
        "Привет",
        "e\u{301}cole",
    ];
    let mut es = vec![E {
        parent: NO_PARENT,
        name: b"r".to_vec(),
        is_dir: true,
        size: 0,
        modified: 0,
    }];
    for n in names {
        es.push(E {
            parent: 0,
            name: n.as_bytes().to_vec(),
            is_dir: false,
            size: 1,
            modified: 1,
        });
    }
    let engine = engine_of(&es);
    let found = |q: &str| -> BTreeSet<String> {
        let h = engine.search(q, Sort::default()).unwrap();
        let rows = h.rows(0, 100);
        assert_eq!(h.count(), rows.len() as u64, "{q}");
        rows.iter()
            .map(|r| r.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    };
    let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
    assert!(!engine.match_accents());
    assert_eq!(
        found("ecole"),
        set(&["École.txt", "ecole.md", "e\u{301}cole"])
    );
    assert_eq!(
        found("ÉCOLE"),
        set(&["École.txt", "ecole.md", "e\u{301}cole"])
    );
    assert_eq!(found("resume"), set(&["RÉSUMÉ.pdf", "résumé.doc"]));
    assert_eq!(found("привет"), set(&["Привет"]));
    assert_eq!(found("accents: école"), set(&["École.txt"]));
    assert_eq!(found("accents: ecole"), set(&["ecole.md"]));
    assert_eq!(found("cole !école"), set(&[]));
    engine.set_match_accents(true);
    assert_eq!(found("RÉSUMÉ"), set(&["RÉSUMÉ.pdf", "résumé.doc"]));
    assert_eq!(found("resume"), set(&[]));
    assert_eq!(
        found("noaccents: resume"),
        set(&["RÉSUMÉ.pdf", "résumé.doc"])
    );
    assert!(engine
        .search("accents: noaccents: a", Sort::default())
        .is_err());
}

#[test]
fn a_long_word_is_cut_between_characters() {
    // 40 two-byte letters: 80 bytes, cut to 32 letters for the scan, tested whole after.
    let word = "é".repeat(40);
    let mut es = vec![E {
        parent: NO_PARENT,
        name: b"r".to_vec(),
        is_dir: true,
        size: 0,
        modified: 0,
    }];
    for n in [format!("x{}", "É".repeat(40)), "é".repeat(39)] {
        es.push(E {
            parent: 0,
            name: n.into_bytes(),
            is_dir: false,
            size: 1,
            modified: 1,
        });
    }
    let engine = engine_of(&es);
    engine.set_match_accents(true);
    let h = engine.search(&word, Sort::default()).unwrap();
    assert_eq!(h.count(), 1);
    engine.set_match_accents(false);
    let h = engine.search(&"e".repeat(40), Sort::default()).unwrap();
    assert_eq!(h.count(), 1);
}

#[test]
fn a_word_longer_than_the_scan_takes_is_found_when_its_fold_fits() {
    // Without accents, "e" and a combining acute (3 bytes) fold to "e" (1 byte).
    let short = "e\u{301}".repeat(25);
    assert!(short.len() > MAX_NEEDLE);
    assert!(fold_name(short.as_bytes(), Fold::Bare).len() <= MAX_NEEDLE);
    // Too long even folded, so it is cut; the part kept is still longer than the scan takes.
    let cut = format!("{}{}", "e\u{301}".repeat(30), "x".repeat(50));
    assert!(fold_name(cut.as_bytes(), Fold::Bare).len() > MAX_NEEDLE);
    // With accents, the Kelvin sign (3 bytes) folds to "k".
    let kelvin = "\u{212A}".repeat(22);
    assert!(kelvin.len() > MAX_NEEDLE);
    assert!(fold_name(kelvin.as_bytes(), Fold::Case).len() <= MAX_NEEDLE);
    let mut es = vec![E {
        parent: NO_PARENT,
        name: b"r".to_vec(),
        is_dir: true,
        size: 0,
        modified: 0,
    }];
    for n in [
        format!("a{}", "\u{e9}".repeat(25)),
        format!("{}{}", "\u{e9}".repeat(30), "x".repeat(50)),
        "k".repeat(22),
    ] {
        es.push(E {
            parent: 0,
            name: n.into_bytes(),
            is_dir: false,
            size: 1,
            modified: 1,
        });
    }
    let engine = engine_of(&es);
    engine.set_match_accents(false);
    assert_eq!(engine.search(&short, Sort::default()).unwrap().count(), 2);
    assert_eq!(engine.search(&cut, Sort::default()).unwrap().count(), 1);
    engine.set_match_accents(true);
    assert_eq!(engine.search(&kelvin, Sort::default()).unwrap().count(), 1);
}

#[test]
fn a_long_word_that_is_not_utf8_is_cut_to_what_the_scan_takes() {
    let marks = "e\u{301}".repeat(30);
    // Not UTF-8 from the start: compared with ASCII folding, so its fold is its own 91 bytes,
    // though its UTF-8 part alone would fold to 30 without accents.
    let early = [&[0xFF][..], marks.as_bytes()].concat();
    // Not UTF-8 only past the first 64 bytes: cut within the UTF-8 text before the fault.
    let late = [marks.as_bytes(), &[0xFF], b"x"].concat();
    for w in [&early, &late] {
        assert!(std::str::from_utf8(w).is_err());
        assert!(w.len() > MAX_NEEDLE);
    }
    let mut es = vec![E {
        parent: NO_PARENT,
        name: b"r".to_vec(),
        is_dir: true,
        size: 0,
        modified: 0,
    }];
    for n in [early.clone(), late.clone(), marks.clone().into_bytes()] {
        es.push(E {
            parent: 0,
            name: n,
            is_dir: false,
            size: 1,
            modified: 1,
        });
    }
    let engine = engine_of(&es);
    for accents in [false, true] {
        engine.set_match_accents(accents);
        for w in [&early, &late] {
            let q = Query {
                terms: vec![w.clone()],
                ..Query::default()
            };
            assert_eq!(engine.search_query(q, Sort::default()).count(), 1, "{w:?}");
        }
    }
}

#[test]
fn in_takes_folder_names_and_partial_paths() {
    // Under /r: each entry as (path below /r, is a folder).
    let below: &[(&str, bool)] = &[
        ("Projects", true),
        ("Projects/App", true),
        ("Projects/App/main.rs", false),
        ("Projects/App/Docs", true),
        ("Projects/App/Docs/guide.md", false),
        ("Projects/Apps", true),
        ("Projects/Apps/other.rs", false),
        ("my docs", true),
        ("my docs/z.txt", false),
        ("docs", true),
        ("docs/App", true),
        ("docs/App/w.txt", false),
        ("Café", true),
        ("Café/menu.txt", false),
        ("Ärger", true),
        ("Ärger/a.txt", false),
        ("מסמכים", true),
        ("מסמכים/חשבון.pdf", false),
        ("Документы", true),
        ("Документы/d.txt", false),
        ("Σχέδια", true),
        ("Σχέδια/s.txt", false),
        ("写真", true),
        ("写真/p.jpg", false),
        ("Re\u{301}sume\u{301}", true),
        ("Re\u{301}sume\u{301}/cv.txt", false),
        ("a", true),
        ("a/a", true),
        ("a/a/a", true),
        ("a/a/a/b", true),
        ("a/a/a/b/q.txt", false),
    ];
    let mut es = tree(1, 0);
    let mut at: std::collections::HashMap<String, u32> = Default::default();
    let top = es.len() as u32 - 1;
    for &(p, is_dir) in below {
        let (parent, name) = match p.rsplit_once('/') {
            Some((dir, name)) => (at[dir], name),
            None => (top, p),
        };
        at.insert(p.to_string(), es.len() as u32);
        es.push(E {
            parent,
            name: name.as_bytes().to_vec(),
            is_dir,
            size: 1,
            modified: 1,
        });
    }
    let engine = engine_of(&es);
    let found = |text: &str| -> Vec<String> {
        let h = engine.search(text, Sort::default()).unwrap();
        let mut got: Vec<String> = h
            .rows(0, 100)
            .iter()
            .map(|r| {
                let p = r.path.to_string_lossy().replace('\\', "/");
                p.split_once("/r/").unwrap().1.to_string()
            })
            .collect();
        got.sort();
        assert_eq!(h.count(), got.len() as u64, "count of {text:?}");
        got
    };
    let sep = std::path::MAIN_SEPARATOR;
    // A whole name, not a part of one (`my docs`), wherever it is; the folder itself left out.
    assert_eq!(
        found("in:docs"),
        ["Projects/App/Docs/guide.md", "docs/App", "docs/App/w.txt"].map(String::from)
    );
    assert_eq!(found("in:DOCS folder:"), ["docs/App"].map(String::from));
    assert_eq!(found("in:doc"), Vec::<String>::new());
    // Every folder of the name, wherever it is.
    assert_eq!(
        found("in:app file:"),
        [
            "Projects/App/Docs/guide.md",
            "Projects/App/main.rs",
            "docs/App/w.txt"
        ]
        .map(String::from)
    );
    // Partial paths: one folder inside the next.
    for text in [
        "in:projects/app file:".to_string(),
        format!("in:projects{sep}app{sep} file:"),
        "in:\"projects/app\" file:".to_string(),
    ] {
        assert_eq!(
            found(&text),
            ["Projects/App/Docs/guide.md", "Projects/App/main.rs"].map(String::from),
            "{text}"
        );
    }
    assert_eq!(found("in:projects/docs"), Vec::<String>::new());
    assert_eq!(
        found("in:app/docs"),
        ["Projects/App/Docs/guide.md"].map(String::from)
    );
    // A repeated name falls back to a shorter start: a/a/a/b holds a/a/b and a/b.
    assert_eq!(found("in:a/b"), ["a/a/a/b/q.txt"].map(String::from));
    assert_eq!(found("in:a/a/b"), ["a/a/a/b/q.txt"].map(String::from));
    assert_eq!(found("in:a/a/a file:"), ["a/a/a/b/q.txt"].map(String::from));
    assert_eq!(found("in:a/a/a/a"), Vec::<String>::new());
    // Spaces in quotes; accents and case as names have them.
    assert_eq!(found("in:\"my docs\""), ["my docs/z.txt"].map(String::from));
    assert_eq!(found("in:cafe"), ["Café/menu.txt"].map(String::from));
    assert_eq!(found("in:cafe accents:"), Vec::<String>::new());
    assert_eq!(
        found("in:CAFÉ accents:"),
        ["Café/menu.txt"].map(String::from)
    );
    assert_eq!(found("in:ärger"), ["Ärger/a.txt"].map(String::from));
    assert_eq!(found("in:ARGER"), ["Ärger/a.txt"].map(String::from));
    // Names in other scripts.
    assert_eq!(found("in:מסמכים"), ["מסמכים/חשבון.pdf"].map(String::from));
    assert_eq!(found("in:документы"), ["Документы/d.txt"].map(String::from));
    assert_eq!(found("in:ДОКУМЕНТЫ"), ["Документы/d.txt"].map(String::from));
    assert_eq!(found("in:σχέδια"), ["Σχέδια/s.txt"].map(String::from));
    assert_eq!(found("in:σχεδια"), ["Σχέδια/s.txt"].map(String::from));
    assert_eq!(found("in:写真"), ["写真/p.jpg"].map(String::from));
    // Composed or decomposed accents, either way round.
    assert_eq!(
        found("in:résumé"),
        ["Re\u{301}sume\u{301}/cv.txt"].map(String::from)
    );
    assert_eq!(
        found("in:resume"),
        ["Re\u{301}sume\u{301}/cv.txt"].map(String::from)
    );
    // With path words and other filters.
    assert_eq!(
        found("in:projects app/ *.md"),
        ["Projects/App/Docs/guide.md"].map(String::from)
    );
    assert_eq!(
        found("in:projects main"),
        ["Projects/App/main.rs"].map(String::from)
    );
    // A full path is still the one folder.
    let full = format!(
        "in:\"{}\" file:",
        path_in(&es, at["Projects/App"] as usize).display()
    );
    assert_eq!(
        found(&full),
        ["Projects/App/Docs/guide.md", "Projects/App/main.rs"].map(String::from)
    );
}

/// Windows shows its own folders by names in the language of its display (`Downloads` as
/// "הורדות"), and `in:` takes those names too once the window hands them over.
#[test]
fn in_takes_the_names_windows_shows_for_its_folders() {
    let below: &[(&str, bool)] = &[
        ("Downloads", true),
        ("Downloads/a.txt", false),
        ("OneDrive", true),
        ("OneDrive/Downloads", true),
        ("OneDrive/Downloads/b.txt", false),
        ("Documents", true),
        ("Documents/x", true),
        ("Documents/x/c.txt", false),
        ("הורדות", true),
        ("הורדות/real.txt", false),
        ("Downloads/Downloads", true),
        ("Downloads/Downloads/Downloads", true),
        ("Downloads/Downloads/Downloads/x", true),
        ("Downloads/Downloads/Downloads/x/deep.txt", false),
    ];
    let mut es = tree(1, 0);
    let mut at: std::collections::HashMap<String, u32> = Default::default();
    let top = es.len() as u32 - 1;
    for &(p, is_dir) in below {
        let (parent, name) = match p.rsplit_once('/') {
            Some((dir, name)) => (at[dir], name),
            None => (top, p),
        };
        at.insert(p.to_string(), es.len() as u32);
        es.push(E {
            parent,
            name: name.as_bytes().to_vec(),
            is_dir,
            size: 1,
            modified: 1,
        });
    }
    let engine = engine_of(&es);
    let found = |text: &str| -> Vec<String> {
        let h = engine.search(text, Sort::default()).unwrap();
        let mut got: Vec<String> = h
            .rows(0, 100)
            .iter()
            .map(|r| {
                let p = r.path.to_string_lossy().replace('\\', "/");
                p.split_once("/r/").unwrap().1.to_string()
            })
            .collect();
        got.sort();
        assert_eq!(h.count(), got.len() as u64, "count of {text:?}");
        got
    };
    // Before the names are known: only a folder that is really named so.
    assert_eq!(found("in:הורדות"), ["הורדות/real.txt"].map(String::from));
    assert_eq!(found("in:מסמכים"), Vec::<String>::new());
    engine.set_shown_names(vec![
        ("הורדות".into(), b"Downloads".to_vec()),
        ("מסמכים".into(), b"Documents".to_vec()),
        ("Загрузки".into(), b"Downloads".to_vec()),
        // The same name in either form adds nothing.
        ("downloads".into(), b"Downloads".to_vec()),
    ]);
    // Every Downloads folder, and the one really named so.
    assert_eq!(
        found("in:הורדות file:"),
        [
            "Downloads/Downloads/Downloads/x/deep.txt",
            "Downloads/a.txt",
            "OneDrive/Downloads/b.txt",
            "הורדות/real.txt"
        ]
        .map(String::from)
    );
    // Every name of the class: Загрузки is Downloads, which is also הורדות.
    assert_eq!(
        found("in:загрузки file:"),
        [
            "Downloads/Downloads/Downloads/x/deep.txt",
            "Downloads/a.txt",
            "OneDrive/Downloads/b.txt",
            "הורדות/real.txt"
        ]
        .map(String::from)
    );
    // The name on disk is the same name: it takes in the one really named so too.
    assert_eq!(
        found("in:downloads file:"),
        [
            "Downloads/Downloads/Downloads/x/deep.txt",
            "Downloads/a.txt",
            "OneDrive/Downloads/b.txt",
            "הורדות/real.txt"
        ]
        .map(String::from)
    );
    // In a partial path, with other words.
    assert_eq!(
        found("in:מסמכים/x"),
        ["Documents/x/c.txt"].map(String::from)
    );
    assert_eq!(
        found("in:onedrive/הורדות"),
        ["OneDrive/Downloads/b.txt"].map(String::from)
    );
    assert_eq!(
        found("in:מסמכים c"),
        ["Documents/x/c.txt"].map(String::from)
    );
    assert_eq!(found("in:מסמכים/הורדות"), Vec::<String>::new());
    // Shown and disk names mixed in one partial path: a repeated name falls back as one.
    for text in [
        "in:הורדות/downloads/x",
        "in:downloads/הורדות/x",
        "in:הורדות/הורדות/x",
    ] {
        assert_eq!(
            found(text),
            ["Downloads/Downloads/Downloads/x/deep.txt"].map(String::from),
            "{text}"
        );
    }
    engine.set_shown_names(Vec::new());
    assert_eq!(found("in:מסמכים"), Vec::<String>::new());
}

/// A folder name copied from a right-to-left chat or page often holds a direction mark that
/// nobody sees: `in:` with the name as it shows still finds it.
#[test]
fn in_looks_past_direction_marks_in_folder_names() {
    let names = [
        "\u{200f}מסמכים",
        "דוחות\u{200e}",
        "\u{2067}תמונות\u{2069}",
        "Docs\u{200f}",
    ];
    let mut es = tree(1, 0);
    let top = es.len() as u32 - 1;
    for n in names {
        let d = es.len() as u32;
        for (parent, name, is_dir) in [(top, n.as_bytes(), true), (d, b"f.txt".as_slice(), false)] {
            es.push(E {
                parent,
                name: name.to_vec(),
                is_dir,
                size: 1,
                modified: 1,
            });
        }
    }
    let engine = engine_of(&es);
    for q in [
        "in:מסמכים",
        "in:דוחות",
        "in:תמונות",
        "in:docs",
        "in:\"docs\"",
    ] {
        assert_eq!(engine.search(q, Sort::default()).unwrap().count(), 1, "{q}");
    }
    // The name pasted with its mark is the same name.
    assert_eq!(
        engine
            .search("in:\u{200f}מסמכים", Sort::default())
            .unwrap()
            .count(),
        1
    );
    // Still the whole name: a part of one finds nothing.
    assert_eq!(
        engine.search("in:מסמך", Sort::default()).unwrap().count(),
        0
    );
}

#[test]
fn a_word_in_an_or_finds_what_it_finds_alone() {
    // A byte that is not UTF-8 is not the U+FFFD shown in its place, to a word in an OR as
    // to one alone, whether the scan or the name test finds it.
    let mut es = vec![E {
        parent: NO_PARENT,
        name: b"r".to_vec(),
        is_dir: true,
        size: 0,
        modified: 0,
    }];
    for n in [&b"a\xFFb"[..], "a\u{FFFD}b".as_bytes(), b"ab"] {
        es.push(E {
            parent: 0,
            name: n.to_vec(),
            is_dir: false,
            size: 1,
            modified: 1,
        });
    }
    let engine = engine_of(&es);
    let count = |q: &str| engine.search(q, Sort::default()).unwrap().count();
    for accents in [false, true] {
        engine.set_match_accents(accents);
        for (alone, joined) in [
            ("\u{FFFD}", "\u{FFFD}|zz"),
            ("a \u{FFFD}", "a \u{FFFD}|zz"),
            ("\u{FFFD}b", "<\u{FFFD}b|zz>"),
            ("!\u{FFFD}", "!<\u{FFFD}|zz>"),
        ] {
            assert_eq!(count(alone), count(joined), "{joined} accents {accents}");
        }
        assert_eq!(count("\u{FFFD}"), 1);
    }
}

#[test]
fn a_name_that_folds_to_nothing_passes_a_path_pattern_ending_at_its_folder() {
    // `path:*/x/` holds for `/r/x/\u{301}`, whose name is the empty string once accents are
    // dropped: the folder `x` is in the set although no name with a letter would pass there.
    let dir = |parent, name: &str| E {
        parent,
        name: name.as_bytes().to_vec(),
        is_dir: true,
        size: 0,
        modified: 0,
    };
    let mut es = vec![dir(NO_PARENT, "r"), dir(0, "x")];
    es.push(E {
        parent: 1,
        name: "\u{301}".as_bytes().to_vec(),
        is_dir: false,
        size: 1,
        modified: 1,
    });
    let engine = engine_of(&es);
    let count = |q: &str| engine.search(q, Sort::default()).unwrap().count();
    let s = std::path::MAIN_SEPARATOR;
    engine.set_match_accents(false);
    assert_eq!(count(&format!("path:*{s}x{s}")), 1);
    assert_eq!(count(&format!("!path:*{s}x{s}")), 2);
    engine.set_match_accents(true);
    assert_eq!(count(&format!("path:*{s}x{s}")), 0);
}

#[test]
fn a_path_pattern_too_large_is_found_out_by_the_search_and_finds_nothing() {
    let file = |parent, name: &str| E {
        parent,
        name: name.as_bytes().to_vec(),
        is_dir: false,
        size: 1,
        modified: 1,
    };
    let mut es = vec![file(NO_PARENT, "r")];
    es[0].is_dir = true;
    es.push(file(0, "a12345678901234567890b"));
    let engine = engine_of(&es);
    for q in [
        "path:regex:a.{20}b",
        "!path:regex:a.{20}b",
        "path:regex:a.{20}b a",
        "path:r path:regex:a.{20}b",
    ] {
        let h = engine.search(q, Sort::default()).expect("parses");
        assert_eq!(h.too_large(), None, "{q}: not tried yet");
        assert_eq!(h.count(), 0, "{q}");
        assert!(h.rows(0, 10).is_empty(), "{q}");
        assert!(engine.top_hits(&h, 5).is_empty(), "{q}");
        let e = h.too_large().expect("the reason");
        assert_eq!(e.word, "a.{20}b");
        assert!(e.reason.contains("too large"), "{}", e.reason);
    }
    let h = engine.search("path:regex:a.{5}", Sort::default()).unwrap();
    assert_eq!(h.count(), 1);
    assert_eq!(h.too_large(), None);
}

#[test]
fn kept_matches_give_the_windows_the_query_gives() {
    // Rows in folders, with names repeated across them.
    let mut es = vec![E {
        parent: NO_PARENT,
        name: b"r".to_vec(),
        is_dir: true,
        size: 0,
        modified: 0,
    }];
    for d in 0..8u32 {
        let dir = es.len() as u32;
        es.push(E {
            parent: 0,
            name: format!("d{d}").into_bytes(),
            is_dir: true,
            size: 0,
            modified: d as i64,
        });
        for i in 0..400u32 {
            es.push(E {
                parent: dir,
                name: format!("f{}.{}", i, ["txt", "rs", "pdf"][(i % 3) as usize]).into_bytes(),
                is_dir: false,
                size: (i * 7919 % 1000) as u64,
                modified: (i * 31 % 500) as i64,
            });
        }
    }
    let engine = engine_of(&es);
    let path = |r: &Row| r.path.clone();
    for q in ["", "f1", "*.rs", "d3/ f", "file: f|d", "!f2 ext:pdf|txt"] {
        for by in [
            SortBy::Name,
            SortBy::Path,
            SortBy::Size,
            SortBy::Modified,
            SortBy::Type,
        ] {
            for descending in [false, true] {
                let sort = Sort { by, descending };
                let label = format!("{q} {by:?} {descending}");
                // From the front, each window alone.
                let fresh = engine.search(q, sort).unwrap();
                let n = fresh.count() as usize;
                let mut want = Vec::new();
                while want.len() < n {
                    let at = want.len();
                    let page = fresh.rows(at, 1000.min(n - at));
                    assert!(!page.is_empty(), "{label}");
                    want.extend(page.iter().map(path));
                }
                let kept = engine.search(q, sort).unwrap();
                assert!(kept.rows_kept(0, 1).is_none(), "{label}");
                assert!(kept.keep(), "{label}");
                for (at, len) in [(0, 10), (n / 2, 50), (n.saturating_sub(7), 50), (n, 5)] {
                    let got: Vec<PathBuf> =
                        kept.rows_kept(at, len).unwrap().iter().map(path).collect();
                    let end = (at + len).min(n);
                    assert_eq!(got, want[at.min(end)..end], "{label} at {at}");
                }
            }
        }
    }
}

/// What background work lists of a folder is what a search finds there, in the same order, and
/// it is not taken for a search.
#[test]
fn files_beneath_a_folder_are_listed_without_a_search() {
    let e = engine_of(&tree(5, 9000));
    let by_path = Sort {
        by: SortBy::Path,
        descending: false,
    };
    let rows = |q: &str| {
        let rows = e.search(q, by_path).unwrap().rows(0, 1 << 20);
        rows.into_iter().map(|r| (r.path, r.size, r.modified))
    };
    let want: Vec<_> = rows("file: in:\"/r\" ext:rs|txt").collect();
    assert!(want.len() > 100, "{}", want.len());
    std::thread::sleep(MAKE_WAY_FOR);
    let quiet = e.shared.searched.quiet_for();
    let list = |most: usize| {
        let mut got = Vec::new();
        e.files_beneath(
            Path::new("/r"),
            &[b"txt", b"rs"],
            &mut |p, size, modified| {
                got.push((p.to_path_buf(), size, modified));
                got.len() < most
            },
        );
        got
    };
    assert_eq!(list(usize::MAX), want);
    assert_eq!(list(7), want[..7]);
    assert!(e.shared.searched.quiet_for() >= quiet);
    // One that runs is made way for, though not for ever.
    let _searching = e.shared.searched.enter();
    let began = Instant::now();
    assert_eq!(list(7), want[..7]);
    assert!(began.elapsed() >= crate::search::MAKE_WAY_AT_MOST);
}

const MAKE_WAY_FOR: Duration = Duration::from_millis(30);
