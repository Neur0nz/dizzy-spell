//! The hostile-file law, as one function a fuzzer, a property test and a replay can all call,
//! for each of two templates: `crafted_open` over an index that keeps no optional attribute,
//! and `crafted_open_attrs` over one that keeps them all.
//!
//! **Law.** Whatever one saved file holds, opening the store gives an error, or a state whose
//! audit (`store::audit`) reports the damage, or a valid state; never a panic, in opening or in
//! the audit. "Whatever" includes files with good checksums: a random flip is already caught
//! by the checksums (`store::tests`), so here the fuzzer's edits are made *inside* the
//! sections of a real saved file and the file is then rebuilt with correct checksums, so that
//! every reader past the checksum sees crafted input. (Format 2 moved most checks from opening
//! to the audit, which the engine runs in the background, so the law covers the two
//! together: whatever is not refused at opening is reported by the audit.)
//!
//! The store reads under `catch_unwind`, which would turn a panic into `Damaged` and hide it.
//! Under libFuzzer a panic aborts at once, before `catch_unwind` sees it, so any panic is a
//! finding. `store::tests` replays inputs with a panic hook that counts panics.
//!
//! `crafted_open_attrs` can also drop a section (or log record) and duplicate one under any
//! ID, since its readers must require each optional section exactly when the manifest's set
//! keeps it. It is a target of its own, with its own saved inputs, so that `crafted_open`'s
//! inputs keep the meaning they were saved with.
//!
//! `crafted_tiny` is the law for the tiny profile's file (`crate::tiny`): whatever it holds
//! with good sums, opening refuses it or every search over it answers (possibly marking the
//! file damaged), never a panic or an allocation beyond what the file's size accounts for.

use super::disk::model::Model;
use super::disk::Disk;
use super::file::{Builder, Kind, Parsed, MAGIC};
use super::log::HEADER;
use super::*;
use crate::attr::{AttrSet, Attrs};
use crate::base::{BuildOptions, EntryInput, NO_PARENT, ROOT};
use crate::needle::MAX_NEEDLE;
use crate::validate::validate_snapshot;
use std::sync::OnceLock;

fn opts() -> StoreOptions {
    StoreOptions {
        checkpoint_bytes: 1 << 20,
        sync_interval: Duration::ZERO,
        retry_interval: Duration::ZERO,
        ..Default::default()
    }
}

/// A store with every kind of file: names, several segments (tiny options), a delta over a
/// merged base, and a log with several batches after the checkpoint. Keeps no optional
/// attribute.
fn template() -> &'static Model {
    static T: OnceLock<Model> = OnceLock::new();
    T.get_or_init(|| saved(AttrSet::EMPTY))
}

/// The template saved with its names compressed: its names files hold the compressed pages
/// (`NamePlace::Compressed`) beside the raw names.
fn template_pages() -> &'static Model {
    static T: OnceLock<Model> = OnceLock::new();
    T.get_or_init(|| saved_with(AttrSet::EMPTY, NamePlace::Compressed))
}

/// The template keeping every optional attribute, with values of every kind: unknown, extreme
/// and ordinary times, owners and flags.
pub(super) fn template_attrs() -> &'static Model {
    static T: OnceLock<Model> = OnceLock::new();
    T.get_or_init(|| {
        saved(
            AttrSet::CREATED
                .union(AttrSet::ACCESSED)
                .union(AttrSet::OWNER)
                .union(AttrSet::FLAGS),
        )
    })
}

/// Some values for entry or change `i`: unknown now and then, extremes among the rest.
fn values(i: u64) -> Attrs {
    if i % 5 == 4 {
        return Attrs::default();
    }
    let t = [i64::MIN + 1, -9, 0, 1_700_000_000, i64::MAX][i as usize % 5];
    Attrs {
        created: t,
        accessed: t.wrapping_add(i as i64 * 3),
        owner: [0, 1000, u32::MAX - 1, 1000][i as usize % 4],
        flags: [0, Attrs::HIDDEN, Attrs::READONLY | Attrs::SYSTEM][i as usize % 3],
    }
}

/// The template's store, keeping `attrs`. With no attributes every value is unknown, which is
/// what the calls without `_with` pass: the store `crafted_open` has always used.
fn saved(attrs: AttrSet) -> Model {
    saved_with(attrs, NamePlace::Auto)
}

/// `saved`, with the names held as `names` says.
fn saved_with(attrs: AttrSet, names: NamePlace) -> Model {
    let extra = |i: u64| {
        if attrs.is_empty() {
            Attrs::default()
        } else {
            values(i)
        }
    };
    let e = |parent, name: &'static str, is_dir, size, modified| EntryInput {
        parent,
        name: name.as_bytes(),
        is_dir,
        size,
        modified,
    };
    let entries = vec![
        e(NO_PARENT, "src", true, 0, 80),
        e(NO_PARENT, "docs", true, 0, 90),
        e(0, "main.rs", false, 9, 600),
        e(0, "lib.rs", false, 8, 500),
        e(1, "a.txt", false, 10, 100),
        e(1, "B.txt", false, 20, 200),
        e(1, "sub", true, 0, 70),
        e(6, "deep.rs", false, 5, 50),
        e(NO_PARENT, "README", false, 1, -5),
        e(NO_PARENT, "N\u{e9}w.zip", false, 1000, 300),
    ];
    let tiny = BuildOptions {
        segment_rows: 3,
        block_rows: 2,
        bitmap_rows: 4,
        dir_chunk: 2,
        leaf_pieces: 2,
        name_chunk_bytes: MAX_NEEDLE + 1,
        count_chunk: 2,
        plain_name_sort: false,
        attrs,
        packed: false,
    };
    let extras: Vec<Attrs> = (0..entries.len() as u64).map(extra).collect();
    let base = Arc::new(Base::build_attrs(&entries, &extras, &tiny).expect("the template builds"));
    let model = Model::default();
    let opt = StoreOptions { names, ..opts() };
    let (mut store, s) =
        Store::create_on(Box::new(model.clone()), b"src", base, opt).expect("the template saves");
    let parts = WriterOptions {
        merge_segments: 1,
        ..WriterOptions::default()
    };
    let mut w = Writer::new(&s, parts);
    w.keep_journal(true);
    let names: [&[u8]; 5] = [b"x.rs", b"Y.TXT", b"new", b"a.txt", b"zz"];
    for round in 0..4u64 {
        for (i, n) in names.iter().enumerate() {
            let k = round * 10 + i as u64;
            let _ = w.put_file_with(ROOT, n, k, round as i64, &extra(k));
        }
        let dir = format!("dir{round}");
        if let Ok(f) = w.put_folder_with(ROOT, dir.as_bytes(), 1, &extra(round + 7)) {
            let _ = w.put_file_with(f, b"inner", round, 2, &extra(round + 3));
        }
        w.remove(ROOT, b"README");
        w.set_mark(format!("mark {round}").as_bytes());
        if let Some(s) = w.publish() {
            let changes = w.take_journal();
            store.save(&s, &changes);
            // The template with attributes also has a delta with run rows, so that its
            // optional run columns hold values; the next round stays in the log.
            if round == 2 && !attrs.is_empty() {
                store.checkpoint(&s).expect("the template saves");
            }
        }
        if round == 1 {
            if let Some(s) = w.merge() {
                store.save(&s, &[]);
            }
        }
    }
    // The log ends with a part of a merge.
    let part = w.merge_part().expect("there is something to merge");
    assert!(w.merging(), "with more to come");
    store.save_part(&part);
    model.clean_copy()
}

fn kind_of(file: &[u8]) -> Option<Kind> {
    if file.len() < 12 || &file[..8] != MAGIC {
        return None;
    }
    Some(match u32::from_le_bytes(file[8..12].try_into().ok()?) {
        1 => Kind::Manifest,
        2 => Kind::Names,
        3 => Kind::Segment,
        4 => Kind::Delta,
        5 => Kind::Log,
        6 => Kind::Tree,
        7 => Kind::Tiny,
        _ => return None,
    })
}

/// Apply the edits in `ops` (four bytes each: which part, what to do, where, a value) to
/// `parts`.
fn edit(parts: &mut [Vec<u8>], ops: &[u8]) {
    if parts.is_empty() {
        return;
    }
    for op in ops.as_chunks::<4>().0 {
        edit_one(parts, op, op[1] % 8);
    }
}

/// `edit`, with two more edits on whole sections: drop the part, or add a copy of it under the
/// ID `op[3]` (which may be one the file has already). `ids` holds each part's ID.
fn edit_sections(ids: &mut Vec<u32>, parts: &mut Vec<Vec<u8>>, ops: &[u8]) {
    for op in ops.as_chunks::<4>().0 {
        if parts.is_empty() {
            return;
        }
        let k = op[0] as usize % parts.len();
        match op[1] % 10 {
            8 => {
                ids.remove(k);
                parts.remove(k);
            }
            9 => {
                let copy = parts[k].clone();
                let at = op[2] as usize % (parts.len() + 1);
                ids.insert(at, op[3] as u32);
                parts.insert(at, copy);
            }
            what => edit_one(parts, op, what),
        }
    }
}

/// One edit of `edit`, `what` in `0..8`, inside the part `op[0]` picks.
fn edit_one(parts: &mut [Vec<u8>], op: &[u8; 4], what: u8) {
    let p = &mut parts[op[0] as usize % parts.len()];
    let at = |len: usize| {
        if len == 0 {
            0
        } else {
            op[2] as usize * 31 % len
        }
    };
    match what {
        0 | 1 => {
            let i = at(p.len());
            if let Some(b) = p.get_mut(i) {
                *b = op[3];
            }
        }
        2 => {
            let i = at(p.len());
            if let Some(b) = p.get_mut(i) {
                *b ^= 1 << (op[3] % 8);
            }
        }
        3 => {
            let i = at(p.len());
            if i < p.len() {
                p.remove(i);
            }
        }
        4 => {
            let i = at(p.len() + 1);
            p.insert(i.min(p.len()), op[3]);
        }
        5 => {
            let i = at(p.len() + 1);
            p.truncate(i);
        }
        6 => {
            // A little-endian word set to a boundary value: 0, 1, a large count, all ones.
            let i = at(p.len()) & !3;
            let v: u32 = [0, 1, 0x7FFF_FFFF, u32::MAX][op[3] as usize % 4];
            if i + 4 <= p.len() {
                p[i..i + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        _ => p.extend_from_slice(&[op[3]; 8]),
    }
}

/// Rebuild a container file from its sections, with correct checksums. An ID may appear
/// twice.
fn rebuild(kind: Kind, ids: &[u32], parts: Vec<Vec<u8>>) -> Vec<u8> {
    let mut b = Builder::new(kind);
    for (id, data) in ids.iter().zip(parts) {
        b.any_bytes(*id, data);
    }
    b.finish()
}

/// A log file's records as payloads, and the file rebuilt from payloads with good sums.
fn log_records(file: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = HEADER;
    while i + 12 <= file.len() {
        let len = u32::from_le_bytes(file[i..i + 4].try_into().unwrap()) as usize;
        let end = i + 12 + len;
        if end > file.len() {
            break;
        }
        out.push(file[i + 12..end].to_vec());
        i = end;
    }
    out
}

fn rebuild_log(header: &[u8], records: Vec<Vec<u8>>) -> Vec<u8> {
    let mut f = header.to_vec();
    for r in records {
        f.extend_from_slice(&(r.len() as u32).to_le_bytes());
        f.extend_from_slice(&crate::hash::xxh64(&r).to_le_bytes());
        f.extend_from_slice(&r);
    }
    f
}

/// The law on one input: `data[0]` picks a saved file, the rest are edits inside it.
pub fn crafted_open(data: &[u8]) {
    law(template(), data, false)
}

/// The law on one input over the template saved with compressed names: `data[0]` picks a
/// saved file, the rest are edits inside it (in the compressed pages, among the rest).
pub fn crafted_open_pages(data: &[u8]) {
    law(template_pages(), data, false)
}

/// The law on one input over the template that keeps every optional attribute: `data[0]`
/// picks a saved file, the rest are edits inside it and of its sections.
pub fn crafted_open_attrs(data: &[u8]) {
    law(template_attrs(), data, true)
}

fn law(template: &Model, data: &[u8], sections: bool) {
    let Some((&pick, ops)) = data.split_first() else {
        return;
    };
    let disk = template.clean_copy();
    let names: Vec<String> = disk.names().into_iter().filter(|n| n != LOCK).collect();
    let name = &names[pick as usize % names.len()];
    let file = disk.clone().read(name).expect("a template file");
    let crafted = match kind_of(&file) {
        Some(Kind::Log) => {
            let mut recs = log_records(&file);
            if sections {
                edit_sections(&mut vec![0; recs.len()], &mut recs, ops);
            } else {
                edit(&mut recs, ops);
            }
            rebuild_log(&file[..HEADER], recs)
        }
        Some(kind) => {
            let parsed = Parsed::parse(&file, kind).expect("the template reads");
            let mut ids: Vec<u32> = parsed.sections().iter().map(|s| s.0).collect();
            let mut parts: Vec<Vec<u8>> = parsed.sections().iter().map(|s| s.1.to_vec()).collect();
            if sections {
                edit_sections(&mut ids, &mut parts, ops);
            } else {
                edit(&mut parts, ops);
            }
            rebuild(kind, &ids, parts)
        }
        None => return,
    };
    disk.poke(name, |d| *d = crafted);
    // Opened with the row side in RAM and on disk: pages read through the pager are checked
    // and bounded as they are read, not at opening, so the audit must report what opening let
    // through. Half the inputs open in the packed profile, which packs at opening what only
    // the audit checks. The same for compressed names, whose pages are decoded as they are
    // read: a search over them must not panic before the audit, and the audit must report them.
    let packed = ops.len() % 2 == 1;
    for (rows, names) in [
        (RowPlace::Ram, NamePlace::Ram),
        (RowPlace::Disk, NamePlace::Ram),
        (RowPlace::Ram, NamePlace::Compressed),
    ] {
        let opt = StoreOptions {
            rows,
            names,
            packed,
            ..opts()
        };
        if let Ok((_store, s)) = Store::open_on(Box::new(disk.clean_copy()), b"src", opt) {
            if names == NamePlace::Compressed {
                // Search and read the hits before the audit, as the app may.
                for q in [&b"a"[..], b"txt", b"dir1", b"inner"] {
                    let rq = crate::rows::RowQuery {
                        text: Some(q),
                        ..Default::default()
                    };
                    if let Ok(h) = s.query(&rq, &crate::rows::RowOptions::default()) {
                        for &hit in &h.rows {
                            let _ = s.path(hit);
                        }
                    }
                }
            }
            if super::audit(&s, &mut || true).is_ok() {
                if let Err(e) = validate_snapshot(&s) {
                    panic!("{name} crafted with {ops:?} opened ({rows:?}, {names:?}, packed {packed}) and passed the audit as an invalid state: {e}");
                }
            }
        }
    }
}

/// The tiny file of the attributes template's snapshot, every section in it.
fn tiny_template() -> &'static [u8] {
    static T: OnceLock<Vec<u8>> = OnceLock::new();
    T.get_or_init(|| {
        let (_store, snap) =
            Store::open_on(Box::new(template_attrs().clean_copy()), b"src", opts())
                .expect("the template opens");
        crate::tiny::Tiny::write_to_vec(&snap, 1).expect("the tiny file writes")
    })
}

/// The law over the tiny file: `data` is edits (four bytes each) of its sections, as
/// `edit_sections`, and two more for its varints and 64-bit counts: `op[1] % 12` of 10 puts
/// nine `0xFF` bytes and a `0x01` (a varint of `u64::MAX`) at the place `op[2]` picks, 11 sets
/// the aligned 64-bit word there to the boundary value `op[3]` picks (0, 1, 2^40,
/// `u64::MAX - 1`, `u64::MAX`). `op[0]` names the section by its ID (`tiny::format`), or,
/// when no section has that ID, by its place in the file.
pub fn crafted_tiny(data: &[u8]) {
    use crate::tiny::{Tiny, TinyPlan};
    let file = tiny_template();
    let parsed = Parsed::parse(file, Kind::Tiny).expect("the template reads");
    let mut ids: Vec<u32> = parsed.sections().iter().map(|s| s.0).collect();
    let mut parts: Vec<Vec<u8>> = parsed.sections().iter().map(|s| s.1.to_vec()).collect();
    for op in data.as_chunks::<4>().0 {
        if parts.is_empty() {
            break;
        }
        // The first byte names a section by its ID when the file has one of that ID, else by
        // its place: saved inputs keep their meaning when sections are added.
        let k = ids
            .iter()
            .position(|&i| i == op[0] as u32)
            .unwrap_or(op[0] as usize % parts.len());
        let p = &mut parts[k];
        // Ops 10 and 11 reach the heads of the first four pages: byte `op[2] % 64` of page
        // `op[2] / 64`.
        let at = (op[2] as usize >> 6) * crate::pager::PAGE + (op[2] as usize & 63);
        match op[1] % 12 {
            10 => {
                let mut v = vec![0xFF; 9];
                v.push(1);
                for (i, b) in v.into_iter().enumerate() {
                    if let Some(x) = p.get_mut(at + i) {
                        *x = b;
                    }
                }
            }
            11 => {
                let i = at & !7;
                let v: u64 = [0, 1, 1 << 40, u64::MAX - 1, u64::MAX][op[3] as usize % 5];
                if i + 8 <= p.len() {
                    p[i..i + 8].copy_from_slice(&v.to_le_bytes());
                }
            }
            _ => edit_sections(&mut ids, &mut parts, &[k as u8, op[1], op[2], op[3]]),
        }
    }
    let crafted = rebuild(Kind::Tiny, &ids, parts);
    let pager = crate::pager::Pager::new(crate::budget::Budget::new(Some(1 << 20)));
    let Ok(t) = Tiny::from_bytes(crafted, &pager) else {
        return;
    };
    tiny_searches(&t, TinyPlan::Auto);
    tiny_searches(&t, TinyPlan::Lists);
}

/// Every kind of search the app asks of a tiny file, with and without hidden rows.
fn tiny_searches(t: &crate::tiny::Tiny, plan: crate::tiny::TinyPlan) {
    use crate::attr::Attr;
    use crate::rows::{Kind as RowKind, Labels, Order, RowQuery, SortKey};
    static LABELS: Labels = Labels {
        known: &[("rs", "Rust")],
        folder: "Folder",
        none: "",
    };
    let rows = t.rows();
    let hidden = [(0, rows / 3), (rows / 2, rows / 2 + 1)];
    let not: &[&[u8]] = &[b"x"];
    let orders = [
        Order::default(),
        Order {
            key: SortKey::Name,
            descending: false,
        },
        Order {
            key: SortKey::Attr(Attr::Size),
            descending: true,
        },
        Order {
            key: SortKey::Attr(Attr::Modified),
            descending: false,
        },
        Order {
            key: SortKey::Attr(Attr::Created),
            descending: true,
        },
        Order {
            key: SortKey::Label(&LABELS),
            descending: true,
        },
        Order {
            key: SortKey::Flags,
            descending: false,
        },
    ];
    for text in [
        None,
        Some(&b"a"[..]),
        Some(b"txt"),
        Some(b"dir1"),
        Some(b"inner"),
    ] {
        for kind in [RowKind::Any, RowKind::Files, RowKind::Folders] {
            for order in orders {
                let mut q = RowQuery {
                    text,
                    kind,
                    order,
                    limit: 20,
                    want_total: true,
                    ..Default::default()
                };
                for h in [&[][..], &hidden] {
                    if let Ok(hits) = t.query_hiding(&q, plan, h) {
                        let _ = t.entries(&hits.rows);
                    }
                    let _ = t.quick_count_hiding(&q, h);
                    // A range answered from its stretch of the sorted copy.
                    if plan == crate::tiny::TinyPlan::Auto {
                        let mut r = q;
                        r.size = Some((1, u64::MAX));
                        if let Ok(hits) = t.query_hiding(&r, crate::tiny::TinyPlan::Stretch, h) {
                            let _ = t.entries(&hits.rows);
                        }
                    }
                }
                q.not = not;
                q.text = None;
                let _ = t.query_planned(&q, plan);
                q.size = Some((1, u64::MAX));
                q.scope = Some(1);
                let _ = t.query_planned(&q, plan);
            }
        }
        let q = RowQuery {
            text,
            ..Default::default()
        };
        let sets: [&[&[u8]]; 2] = [&[b"txt"], &[b"rs", b"md"]];
        let _ = t.query_tabs(&q, &sets);
    }
    let _ = t.folder_by_path(&[b"dir1", b"inner"]);
}
