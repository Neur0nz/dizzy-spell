//! What each saved file holds, and how it is turned back into memory.
//!
//! What a base derives from its primary data and costs time to derive is saved beside it, so
//! that opening reads instead of deriving (format 2): the dictionary's starts, rank table and
//! byte counts, its signatures, one- and two-byte count tables and extensions, each segment's
//! name-to-entries list, and the base's directory with its folder counts per name. Reading
//! checks only the shape of what it reads (every read in bounds); whether each derived part
//! is what its data derives, and every other invariant, is checked by the audit
//! (`store::audit`) in the background after opening. What is cheap to derive (the order map,
//! the delta's runs and their second ordering, the three-byte count table) is still derived.
//!
//! | File | Holds |
//! |---|---|
//! | `names-G` | The dictionary's names in ID order and each name's entry count, its starts, rank table and byte counts, signatures, one- and two-byte count tables, and extensions |
//! | `seg-G` | One segment's folder table, name column, flags, and packed size and time columns, a packed column per optional attribute the index keeps, and its name-to-entries list |
//! | `tree-T` | The base's directory (each folder ID's position, parent and name) and its folder counts per name |
//! | `delta-V` | The snapshot of version V over its base: changed directory entries, the order map's pieces, the new-folder table, dead base rows, the living run rows (with a column per optional attribute kept), the new names, changed entry counts |
//! | `manifest` | The files above that make the current state, the first log file, the source's identity, the build options, and the optional attributes kept when there are any |
//!
//! Every file but the log is a container of sections (`store::file`), each on whole 4 KiB pages
//! with a checksum per page.
//!
//! An index that keeps no optional attribute (`AttrSet::EMPTY`) is saved exactly as before they
//! existed: no section of theirs, in any file. One that keeps some has a section for exactly
//! those, and reading requires each one it keeps and refuses each one it does not. The hidden,
//! read-only and system flags are bits of the flags every row has, allowed only with
//! `AttrSet::FLAGS`.

use super::file::{Bad, Builder, Kind, Parsed, Plan, Reader, Sink};
use crate::attr::{bias, unbias};
use crate::attr::{Attr, AttrSet, Attrs, Optional};
use crate::base::{Base, BuildOptions, Segment, FLAG_DIR};
use crate::chunks::{Bits, Chunked};
use crate::column::Column;
use crate::compress::{CompressedNames, MadePages, ReadPages, SLACK};
use crate::counts::CountTables;
use crate::delta::{AllNames, Run, RunRow};
use crate::dict::{Dictionary, NameSource, BLOCK, PAD};
use crate::ext::{ExtTable, Extensions};
use crate::fold::SEP;
use crate::listed::ListedTimes;
use crate::paged::U32s;
use crate::pager::{OnDisk, Pager};
use crate::postings::{Postings, Present};
use crate::search::NameIndex;
use crate::signature::Signatures;
use crate::snapshot::Snapshot;
use crate::spill::Scratch;
use crate::tree::{place_of, DirEntry, Directory, OrderMap, Piece, FREE};
use std::io;
use std::sync::Arc;

/// The most folder IDs a saved directory may claim: a bound on what reading allocates. IDs are
/// not reused, so a directory may be longer than its living folders; a longer one than this is
/// treated as damage and rebuilt.
const MAX_IDS: u64 = 1 << 27;

fn names_bytes(names: impl Iterator<Item = Vec<u8>>) -> Vec<u8> {
    let mut out = Vec::new();
    for n in names {
        out.extend_from_slice(&n);
        out.push(SEP);
    }
    out
}

/// Split names joined by the separator, each ending in it. Fails on an empty name.
fn split_names(b: &[u8]) -> Result<Vec<&[u8]>, Bad> {
    if b.is_empty() {
        return Ok(Vec::new());
    }
    if b.last() != Some(&SEP) {
        return Err("a name list does not end in the separator".into());
    }
    let v: Vec<&[u8]> = b[..b.len() - 1].split(|&c| c == SEP).collect();
    if v.iter().any(|n| n.is_empty()) {
        return Err("a name list holds an empty name".into());
    }
    Ok(v)
}

// ---- names-G ----

const N_NAMES: u32 = 1;
const N_WEIGHTS: u32 = 2;
const N_OFFSETS: u32 = 3;
const N_RANK: u32 = 4;
const N_HIST: u32 = 5;
/// Section 6 held the trigram-only signatures (`BUCKETS` rows); it is no longer written. A
/// file that has it and not `N_SIGNATURES` gets its signatures built from the names on
/// opening, as derived parts are, until it is next saved.
const N_SIGNATURES_TRIGRAMS: u32 = 6;
/// The one-byte count table: names, then entries; then the two-byte table the same way.
const N_G1_NAMES: u32 = 7;
const N_G1_ENTRIES: u32 = 8;
const N_G2_NAMES: u32 = 9;
const N_G2_ENTRIES: u32 = 10;
/// The extensions: folded bytes, starts, each name's extension, names and entries per
/// extension.
const N_EXT_BYTES: u32 = 11;
const N_EXT_STARTS: u32 = 12;
const N_EXT_OF_NAME: u32 = 13;
const N_EXT_NAMES: u32 = 14;
const N_EXT_ENTRIES: u32 = 15;
/// The signatures: trigram rows, then quadgram rows (`signature::ROWS`).
const N_SIGNATURES: u32 = 16;
/// The names as compressed pages (`compress`), written when the index holds them so (the
/// compressed name rung of the RAM limit), beside the raw names that every reader reads.
/// Sizes (raw bytes, most raw bytes and most names of a page), each table's 256 symbols and
/// 256 lengths, the pages, their starts, first names, tables and reach, and the bytes and
/// starts of each page's first name.
const N_PACKED_META: u32 = 17;
const N_PACKED_SYM: u32 = 18;
const N_PACKED_LEN: u32 = 19;
const N_PACKED_DATA: u32 = 20;
const N_PACKED_AT: u32 = 21;
const N_PACKED_FIRST: u32 = 22;
const N_PACKED_TABLE: u32 = 23;
const N_PACKED_REACH: u32 = 24;
const N_PACKED_HEADS: u32 = 25;
const N_PACKED_HEAD_AT: u32 = 26;

fn get_pairs(r: &mut Reader, names: u32, entries: u32) -> Result<Vec<(u32, u64)>, Bad> {
    let (n, e) = (r.u32s(names)?, r.u64s(entries)?);
    if n.len() != e.len() {
        return Err(format!("sections {names} and {entries} differ in length"));
    }
    Ok(n.into_iter().zip(e).collect())
}

#[cfg(test)]
pub(crate) fn write_names(ix: &NameIndex) -> Vec<u8> {
    names_plan(ix).into_vec()
}

/// The names file of `ix`, made as it is written. Compressed names are decoded a page at a
/// time, once, for the raw names, their starts and the rank table, never whole.
pub(crate) fn names_plan(ix: &NameIndex) -> Plan<'_> {
    let held = ix.dictionary();
    let mut b = Plan::new(Kind::Names);
    if let Some(c) = held.packed() {
        let p = c.saved();
        b.owned(N_PACKED_META, u64_bytes(&p.meta))
            .owned(N_PACKED_SYM, u64_bytes(&p.sym))
            .owned(N_PACKED_LEN, p.len)
            .bytes(N_PACKED_DATA, p.data)
            .u64s(N_PACKED_AT, p.at)
            .u32s(N_PACKED_FIRST, p.first)
            .bytes(N_PACKED_TABLE, p.table_of)
            .u32s(N_PACKED_REACH, p.last_window)
            .bytes(N_PACKED_HEADS, p.heads)
            .u32s(N_PACKED_HEAD_AT, p.head_at);
        let n = held.names();
        let len = held.len_bytes();
        let blocks = len.div_ceil(BLOCK);
        let sa = b.reserve(N_NAMES, len as u64);
        b.u32s(N_WEIGHTS, held.weights());
        let so = b.reserve(N_OFFSETS, (n as u64 + 1) * 4);
        let sr = b.reserve(N_RANK, (blocks as u64 + 1) * 4);
        b.job(vec![sa, so, sr], move |s| raw_from_pages(c, n, len, s));
    } else {
        b.bytes(N_NAMES, &held.arena()[..held.len_bytes()])
            .u32s(N_WEIGHTS, held.weights())
            .u32s(N_OFFSETS, held.offsets())
            .u32s(N_RANK, held.rank());
    }
    b.u64s(N_HIST, held.hist())
        .u64s(N_SIGNATURES, &ix.sig.slices);
    plan_pairs(&mut b, N_G1_NAMES, N_G1_ENTRIES, &ix.counts.g1);
    plan_pairs(&mut b, N_G2_NAMES, N_G2_ENTRIES, &ix.counts.g2);
    let (bytes, starts, counts) = ix.ext.parts();
    b.bytes(N_EXT_BYTES, bytes)
        .u32s(N_EXT_STARTS, starts)
        .u32_iter(
            N_EXT_OF_NAME,
            ix.ext.names(),
            (0..ix.ext.names() as u32).map(|id| ix.ext.of_name(id)),
        );
    plan_pairs(&mut b, N_EXT_NAMES, N_EXT_ENTRIES, counts);
    b
}

/// The names file `names_plan` writes, of names held elsewhere (`first::save`): `src` with
/// their compressed pages when `pages` (their data in the scratch file, `MadePages::data_len`
/// bytes), their count tables and their extensions. Signatures are made a band at a time,
/// `band` bytes of them in memory, on up to `lanes` threads.
#[allow(clippy::type_complexity)]
pub(crate) fn streamed_names_plan<'a>(
    src: &'a dyn NameSource,
    pages: Option<(&'a MadePages, &'a Scratch)>,
    counts: &'a (Vec<(u32, u64)>, Vec<(u32, u64)>),
    ext: &'a ExtTable,
    lanes: usize,
    band: usize,
) -> Plan<'a> {
    let mut b = Plan::new(Kind::Names);
    if let Some((p, data)) = pages {
        let (meta, sym, len) = p.saved_tables();
        b.owned(N_PACKED_META, u64_bytes(&meta))
            .owned(N_PACKED_SYM, u64_bytes(&sym))
            .owned(N_PACKED_LEN, len)
            .made(N_PACKED_DATA, p.data_len(), move |s| {
                copy_scratch(data, p.data_len(), &mut |piece| s.put(0, piece))
            })
            .u64s(N_PACKED_AT, &p.at)
            .u32s(N_PACKED_FIRST, &p.first)
            .bytes(N_PACKED_TABLE, &p.table_of)
            .u32s(N_PACKED_REACH, &p.last_window)
            .bytes(N_PACKED_HEADS, &p.heads)
            .u32s(N_PACKED_HEAD_AT, &p.head_at);
    }
    let n = src.names();
    let len = src.len();
    let blocks = len.div_ceil(BLOCK);
    let sa = b.reserve(N_NAMES, len as u64);
    b.made(N_WEIGHTS, n as u64 * 4, move |s| {
        src.weights(&mut |w| s.put_u32s(0, w))
    });
    let so = b.reserve(N_OFFSETS, (n as u64 + 1) * 4);
    let sr = b.reserve(N_RANK, (blocks as u64 + 1) * 4);
    b.job(vec![sa, so, sr], move |s| {
        raw_sections(len, s, &mut |f| {
            src.each_name(&mut |_, _, name, _| {
                f(name);
                Ok(())
            })
        })
    });
    b.owned(N_HIST, u64_bytes(&src.hist())).made(
        N_SIGNATURES,
        Signatures::streamed_bytes(len),
        move |s| Signatures::write_streamed(src, lanes, band, &mut |row| s.put_u64s(0, row)),
    );
    plan_pairs(&mut b, N_G1_NAMES, N_G1_ENTRIES, &counts.0);
    plan_pairs(&mut b, N_G2_NAMES, N_G2_ENTRIES, &counts.1);
    b.bytes(N_EXT_BYTES, &ext.arena)
        .u32s(N_EXT_STARTS, &ext.offsets)
        .made(N_EXT_OF_NAME, n as u64 * 4, move |s| {
            let mut folded = Vec::new();
            let mut run = Vec::with_capacity(1 << 14);
            src.each_name(&mut |_, _, name, _| {
                run.push(ext.of(name, &mut folded));
                if run.len() == run.capacity() {
                    s.put_u32s(0, &run)?;
                    run.clear();
                }
                Ok(())
            })?;
            s.put_u32s(0, &run)
        });
    plan_pairs(&mut b, N_EXT_NAMES, N_EXT_ENTRIES, &ext.counts);
    b
}

/// The first `len` bytes of `f`, a piece at a time.
fn copy_scratch(
    f: &Scratch,
    len: u64,
    out: &mut dyn FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut buf = vec![0u8; 1 << 20];
    let mut at = 0u64;
    while at < len {
        let k = (len - at).min(buf.len() as u64) as usize;
        f.read_at(&mut buf[..k], at)?;
        out(&buf[..k])?;
        at += k as u64;
    }
    Ok(())
}

fn u64_bytes(v: &[u64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn plan_pairs<'a>(b: &mut Plan<'a>, names: u32, entries: u32, v: &'a [(u32, u64)]) {
    b.u32_iter(names, v.len(), v.iter().map(|p| p.0)).u64_iter(
        entries,
        v.len(),
        v.iter().map(|p| p.1),
    );
}

/// The raw names (`len` bytes with terminators), their starts and the rank table, as a raw
/// dictionary holds them, from the `n` names of compressed pages, in one pass (the job's
/// sections 0, 1 and 2). Pages that decode to another length (a damaged file) fail the write.
fn raw_from_pages(c: &CompressedNames, n: usize, len: usize, s: &mut Sink<'_>) -> io::Result<()> {
    raw_sections(len, s, &mut |f| {
        c.for_names(0, n as u32, |_, name: &[u8]| f(name));
        Ok(())
    })
}

/// `raw_from_pages` of the names `each` hands out in order, `len` raw bytes with their
/// terminators.
#[allow(clippy::type_complexity)]
fn raw_sections(
    len: usize,
    s: &mut Sink<'_>,
    each: &mut dyn FnMut(&mut dyn FnMut(&[u8])) -> io::Result<()>,
) -> io::Result<()> {
    const RUN: usize = 64 << 10;
    let mut err = None;
    let mut pos = 0usize;
    let mut seps = 0u32;
    let mut next_blk = 0usize;
    let (mut names, mut starts, mut rank) = (
        Vec::with_capacity(RUN + 4096),
        Vec::with_capacity(RUN),
        Vec::with_capacity(RUN),
    );
    let flush = |s: &mut Sink<'_>,
                 names: &mut Vec<u8>,
                 starts: &mut Vec<u32>,
                 rank: &mut Vec<u32>|
     -> io::Result<()> {
        s.put(0, names)?;
        s.put_u32s(1, starts)?;
        s.put_u32s(2, rank)?;
        names.clear();
        starts.clear();
        rank.clear();
        Ok(())
    };
    each(&mut |name: &[u8]| {
        if err.is_some() {
            return;
        }
        starts.push(pos as u32);
        names.extend_from_slice(name);
        names.push(SEP);
        // The terminator sits at `pos + name.len()`: blocks starting at or before it have
        // the terminators so far before them.
        let t = pos + name.len();
        while next_blk * BLOCK <= t {
            rank.push(seps);
            next_blk += 1;
        }
        seps += 1;
        pos = t + 1;
        if names.len() >= RUN || starts.len() >= RUN || rank.len() >= RUN {
            if let Err(e) = flush(s, &mut names, &mut starts, &mut rank) {
                err = Some(e);
            }
        }
    })?;
    if let Some(e) = err {
        return Err(e);
    }
    if pos != len {
        return Err(io::Error::other(
            "the compressed names decode to another length",
        ));
    }
    starts.push(pos as u32);
    // The last block reaches into the padding, which is all terminators.
    let blocks = len.div_ceil(BLOCK);
    while next_blk <= blocks {
        rank.push(seps + (next_blk * BLOCK).saturating_sub(len) as u32);
        next_blk += 1;
    }
    flush(s, &mut names, &mut starts, &mut rank)
}

/// Whether a names file holds the names as compressed pages too.
pub(crate) fn has_pages(r: &Reader) -> bool {
    r.has(N_PACKED_META)
}

/// The compressed pages of a names file, for a dictionary of `names` names and `raw` bytes.
fn read_pages(r: &mut Reader, names: usize, raw: usize) -> Result<CompressedNames, Bad> {
    let pages = ReadPages {
        meta: r.u64s(N_PACKED_META)?,
        sym: r.u64s(N_PACKED_SYM)?,
        len: r.bytes(N_PACKED_LEN)?,
        data: r.bytes_with(N_PACKED_DATA, SLACK)?,
        at: r.u64s(N_PACKED_AT)?,
        first: r.u32s(N_PACKED_FIRST)?,
        table_of: r.bytes(N_PACKED_TABLE)?,
        last_window: r.u32s(N_PACKED_REACH)?,
        heads: r.bytes(N_PACKED_HEADS)?,
        head_at: r.u32s(N_PACKED_HEAD_AT)?,
    };
    CompressedNames::from_saved(names, raw, pages)
}

fn read_hist(r: &mut Reader) -> Result<[u64; 256], Bad> {
    r.u64s(N_HIST)?
        .try_into()
        .map_err(|_| "the byte counts have the wrong length".to_string())
}

/// The name index a names file holds, its every page checked and the shape of every part,
/// nothing derived again. With `compressed`, the names are held as compressed pages: read so
/// when the file has them (the raw names, their starts and rank table are not read then, and
/// their pages not checked), else compressed now.
pub(crate) fn read_names(mut r: Reader, compressed: bool) -> Result<NameIndex, Bad> {
    // Sections are read in the order the file holds them where the dictionary allows, so that
    // a sequential reader (`Reader::sequential`) reads the file front to back.
    let mut dict = if compressed && has_pages(&r) {
        let (_, raw) = r.place(N_NAMES)?;
        r.place(N_OFFSETS)?;
        r.place(N_RANK)?;
        let weights = r.u32s(N_WEIGHTS)?;
        let hist = read_hist(&mut r)?;
        let raw = usize::try_from(raw).map_err(|_| "the names are too long".to_string())?;
        let c = read_pages(&mut r, weights.len(), raw)?;
        Dictionary::from_pages(c, raw, weights, hist)?
    } else {
        // Room for the padding the dictionary adds, so that its arena never grows.
        let arena = r.bytes_with(N_NAMES, BLOCK + PAD)?;
        let weights = r.u32s(N_WEIGHTS)?;
        let offsets = r.u32s(N_OFFSETS)?;
        let rank = r.u32s(N_RANK)?;
        let hist = read_hist(&mut r)?;
        Dictionary::from_saved(arena, offsets, rank, weights, hist)?
    };
    let sig = if r.has(N_SIGNATURES) || !r.has(N_SIGNATURES_TRIGRAMS) {
        Signatures::from_saved(&dict, r.u64s(N_SIGNATURES)?)?
    } else {
        Signatures::build(&dict.unpacked())
    };
    let counts = CountTables::from_saved(
        get_pairs(&mut r, N_G1_NAMES, N_G1_ENTRIES)?,
        get_pairs(&mut r, N_G2_NAMES, N_G2_ENTRIES)?,
    )?;
    let ext = Extensions::from_saved(
        r.bytes(N_EXT_BYTES)?,
        r.u32s(N_EXT_STARTS)?,
        r.u32s(N_EXT_OF_NAME)?,
        get_pairs(&mut r, N_EXT_NAMES, N_EXT_ENTRIES)?,
        dict.names(),
    )?;
    if compressed && !dict.is_compressed() {
        dict.compress();
    }
    // Sections whose place was taken (the raw names beside their pages) stay unchecked.
    r.finish()?;
    Ok(NameIndex::from_saved(dict, sig, counts, ext))
}

// ---- seg-G ----

const S_META: u32 = 1; // generation, name bound, rows
const S_FIRST_ROW: u32 = 2;
const S_FOLDER_IDS: u32 = 3;
const S_HINT: u32 = 4;
const S_DIR_ROWS: u32 = 5;
const S_DIR_IDS: u32 = 6;
const S_NAME_IDS: u32 = 7;
const S_FLAGS: u32 = 8;
/// A column's parts at `base + 0..5`: mins, maxs, widths, offsets, data.
const S_SIZE: u32 = 10;
const S_MODIFIED: u32 = 20;
/// The optional columns, at `Attr::optional`, each at `base + 0..5` like size; written only
/// when the index keeps the attribute. Created and accessed are biased like modified, the
/// owner is the user ID.
const S_CREATED: u32 = 30;
const S_ACCESSED: u32 = 40;
const S_OWNER: u32 = 50;
const S_EXTRA: [u32; 3] = [S_CREATED, S_ACCESSED, S_OWNER];
/// The name-to-entries list: its form (0 bitmap, 1 sparse); the bitmap and its rank, or the
/// sorted IDs; each name's start among the rows; the rows.
const S_LIST_FORM: u32 = 60;
const S_LIST_BITS: u32 = 61;
const S_LIST_RANK: u32 = 62;
const S_LIST_IDS: u32 = 63;
const S_LIST_STARTS: u32 = 64;
const S_LIST_ROWS: u32 = 65;

fn get_column(r: &mut Reader, at: u32, rows: usize, block_rows: usize) -> Result<Column, Bad> {
    Ok(Column::from_parts(
        rows,
        block_rows,
        r.u64s(at)?,
        r.u64s(at + 1)?,
        r.bytes(at + 2)?,
        r.u32s(at + 3)?,
        r.bytes(at + 4)?,
    ))
}

#[cfg(test)]
pub(crate) fn write_segment(seg: &Segment) -> Vec<u8> {
    segment_plan(seg).into_vec()
}

fn plan_column<'a>(b: &mut Plan<'a>, at: u32, c: &'a Column) {
    b.u64s(at, &c.mins)
        .u64s(at + 1, &c.maxs)
        .bytes(at + 2, &c.widths)
        .u32s(at + 3, &c.offsets)
        .bytes(at + 4, &c.data);
}

/// Values of `v` as a section, read a run at a time, uncached, when on disk.
fn plan_paged<'a>(b: &mut Plan<'a>, id: u32, v: &'a U32s) {
    let n = v.len();
    b.made(id, n as u64 * 4, move |s| {
        const RUN: usize = 64 << 10;
        let mut a = 0;
        while a < n {
            let e = (a + RUN).min(n);
            s.put_u32s(0, &v.sweep(a, e))?;
            a = e;
        }
        Ok(())
    });
}

/// A segment file, made as it is written: nothing of the segment is copied whole.
pub(crate) fn segment_plan(seg: &Segment) -> Plan<'_> {
    let mut b = Plan::new(Kind::Segment);
    b.owned(
        S_META,
        u64_bytes(&[seg.generation, seg.name_bound as u64, seg.rows() as u64]),
    );
    b.u32_iter(S_FIRST_ROW, seg.first_row.len(), seg.first_row.iter());
    b.u32_iter(S_FOLDER_IDS, seg.folder_ids.len(), seg.folder_ids.iter());
    b.u32_iter(S_HINT, seg.hint.len(), seg.hint.iter());
    b.u32_iter(S_DIR_ROWS, seg.dir_rows.len(), seg.dir_rows.iter());
    b.u32_iter(S_DIR_IDS, seg.dir_ids.len(), seg.dir_ids.iter());
    plan_paged(&mut b, S_NAME_IDS, &seg.name_ids);
    let flags = &seg.flags;
    // Borrowed as held when plain; packed flags are unpacked for the file, as they are saved.
    b.made(S_FLAGS, flags.len() as u64, move |s| {
        s.put(0, &flags.load())
    });
    plan_column(&mut b, S_SIZE, &seg.size);
    plan_column(&mut b, S_MODIFIED, &seg.modified);
    for (col, at) in seg.extra.iter().zip(S_EXTRA) {
        if let Some(c) = col {
            plan_column(&mut b, at, c);
        }
    }
    let list = &seg.postings;
    match &list.present {
        Present::Bitmap { bits, rank } => {
            b.owned(S_LIST_FORM, u64_bytes(&[0]))
                .u64s(S_LIST_BITS, bits)
                .u32s(S_LIST_RANK, rank);
        }
        Present::Sparse { ids } => {
            b.owned(S_LIST_FORM, u64_bytes(&[1])).u32s(S_LIST_IDS, ids);
        }
    }
    plan_paged(&mut b, S_LIST_STARTS, &list.starts);
    plan_paged(&mut b, S_LIST_ROWS, &list.rows);
    b
}

/// Bytes of a segment file's row side: what `read_segment` leaves on disk with a pager.
pub(crate) fn row_side_bytes(r: &Reader) -> u64 {
    [S_NAME_IDS, S_LIST_ROWS]
        .iter()
        .filter_map(|&id| r.len_of(id))
        .sum()
}

/// A segment read back, for an index built with `opt`, its every page checked, its list read
/// rather than built, and its shape checked (`check_segment_shape`): every read of it stays in
/// bounds. The rest of `check_segment` is the audit's.
///
/// With a pager, the row side (name IDs, and the list's starts and rows) stays on disk and is
/// read through it: those pages are checked, and their values bounded, as they are read.
///
/// With `rebuild_lists` (and no pager), the list is not read but built again from the name
/// IDs (`Postings::build`, what the audit compares the saved one with): for a hard drive,
/// where reading it (about 6 bytes per entry) costs more than building it.
pub(crate) fn read_segment(
    mut r: Reader,
    opt: &BuildOptions,
    pager: Option<&Pager>,
    rebuild_lists: bool,
) -> Result<Segment, Bad> {
    let block_rows = opt.block_rows;
    let rebuild_lists = rebuild_lists && pager.is_none();
    if rebuild_lists {
        // Placed before the first read, so that a sequential reader stops short of them.
        for id in [
            S_LIST_FORM,
            S_LIST_BITS,
            S_LIST_RANK,
            S_LIST_IDS,
            S_LIST_STARTS,
            S_LIST_ROWS,
        ] {
            if r.has(id) {
                r.place(id)?;
            }
        }
    }
    let meta = r.u64s(S_META)?;
    let &[generation, name_bound, rows] = meta.as_slice() else {
        return Err("a segment's header has the wrong length".into());
    };
    if name_bound > u32::MAX as u64 || rows > u32::MAX as u64 {
        return Err("a segment's row count or name bound is wrong".into());
    }
    // Where each paged section is, as (offset, values), or its values read now.
    let paged = |r: &mut Reader, id: u32| -> Result<Result<(u64, usize), Vec<u32>>, Bad> {
        if pager.is_none() {
            return Ok(Err(r.u32s(id)?));
        }
        let (at, len) = r.place(id)?;
        if !len.is_multiple_of(4) {
            return Err(format!(
                "section {id} is not a whole number of 4-byte values"
            ));
        }
        Ok(Ok((at, (len / 4) as usize)))
    };
    let name_ids = paged(&mut r, S_NAME_IDS)?;
    let name_count = match &name_ids {
        Ok((_, n)) => *n,
        Err(v) => v.len(),
    };
    // A paged name ID is clamped below the bound as its page is read: a segment with rows
    // and no names cannot be read that way.
    if rows != name_count as u64 || (pager.is_some() && rows > 0 && name_bound == 0) {
        return Err("a segment's row count or name bound is wrong".into());
    }
    let rows = rows as usize;
    let mut extra: Optional<Column> = Default::default();
    for ((attr, at), out) in Attr::OPTIONAL.into_iter().zip(S_EXTRA).zip(&mut extra) {
        if opt.attrs.contains(attr.needs()) {
            *out = Some(get_column(&mut r, at, rows, block_rows)?);
        } else if (at..at + 5).any(|id| r.has(id)) {
            return Err(format!(
                "a segment has a {attr:?} column its index does not keep"
            ));
        }
    }
    let lists = if rebuild_lists {
        None
    } else {
        let present = match r.u64s(S_LIST_FORM)?.as_slice() {
            [0] if !r.has(S_LIST_IDS) => Present::Bitmap {
                bits: r.u64s(S_LIST_BITS)?,
                rank: r.u32s(S_LIST_RANK)?,
            },
            [1] if !r.has(S_LIST_BITS) && !r.has(S_LIST_RANK) => Present::Sparse {
                ids: r.u32s(S_LIST_IDS)?,
            },
            _ => return Err("a segment's list has no form, or parts of both".into()),
        };
        // The starts stay in RAM (about 1 byte per entry): a lookup then reads only the pages
        // of the rows it wants, with no dependent read first.
        let starts = r.u32s(S_LIST_STARTS)?;
        let list_rows = paged(&mut r, S_LIST_ROWS)?;
        Some((present, starts, list_rows))
    };
    let first_row = r.u32s(S_FIRST_ROW)?;
    let folder_ids = r.u32s(S_FOLDER_IDS)?;
    let hint = r.u32s(S_HINT)?;
    let dir_rows = r.u32s(S_DIR_ROWS)?;
    let dir_ids = r.u32s(S_DIR_IDS)?;
    let flags = r.bytes(S_FLAGS)?;
    let size = get_column(&mut r, S_SIZE, rows, block_rows)?;
    let modified = get_column(&mut r, S_MODIFIED, rows, block_rows)?;
    let (name_ids, postings) = match (pager, name_ids, lists) {
        (None, Err(name_ids), None) => {
            r.finish()?;
            if name_ids.iter().any(|&n| n as u64 >= name_bound) {
                return Err("a segment has a name ID out of bounds".into());
            }
            let p = Postings::build(&name_ids, name_bound as usize);
            (U32s::from(name_ids), p)
        }
        (None, Err(name_ids), Some((present, starts, Err(list_rows)))) => {
            r.finish()?;
            let p = Postings::from_saved(present, starts, list_rows, name_bound as usize, rows)?;
            (U32s::from(name_ids), p)
        }
        (Some(pager), Ok(n), Some((present, starts, Ok(lr)))) => {
            let file = r.finish_paged(pager)?;
            let on = |(at, len): (u64, usize), max: u32| {
                U32s::Disk(OnDisk::new(file.clone(), at, len, max))
            };
            let last_row = (rows as u32).saturating_sub(1);
            let name_ids = on(n, (name_bound as u32).saturating_sub(1));
            let p = Postings::from_paged(
                present,
                U32s::from(starts),
                on(lr, last_row),
                name_bound as usize,
                rows,
            )?;
            (name_ids, p)
        }
        _ => unreachable!("every paged section is read the same way"),
    };
    let seg = Segment {
        generation,
        name_bound: name_bound as u32,
        first_row: first_row.into(),
        folder_ids: folder_ids.into(),
        hint: hint.into(),
        dir_rows: dir_rows.into(),
        dir_ids: dir_ids.into(),
        postings,
        name_ids,
        flags: flags.into(),
        size,
        modified,
        extra,
    };
    crate::check_base::check_segment_shape(&seg, opt)?;
    Ok(seg)
}

/// The row side of `seg` (its name IDs and list rows) as the segment file `r`, written from
/// it, holds them, read through `pager`: for `seg` to read them from there instead of where
/// it holds them now (`Store::rehome_in_place`). The file must be `seg`'s: its generation,
/// name bound and rows, and the two sections' lengths.
pub(crate) fn paged_rows(mut r: Reader, seg: &Segment, pager: &Pager) -> Result<(U32s, U32s), Bad> {
    let rows = seg.rows();
    if r.u64s(S_META)? != [seg.generation, seg.name_bound as u64, rows as u64] {
        return Err("the segment file holds another segment".into());
    }
    let (n_at, n_len) = r.place(S_NAME_IDS)?;
    let (l_at, l_len) = r.place(S_LIST_ROWS)?;
    if n_len != rows as u64 * 4 || l_len != seg.postings.rows.len() as u64 * 4 {
        return Err("the segment file's rows have other lengths".into());
    }
    let file = r.finish_paged(pager)?;
    let last_row = rows.saturating_sub(1);
    Ok((
        U32s::Disk(OnDisk::new(
            file.clone(),
            n_at,
            rows as usize,
            seg.name_bound.saturating_sub(1),
        )),
        U32s::Disk(OnDisk::new(file, l_at, l_len as usize / 4, last_row)),
    ))
}

// ---- tree-T ----

/// The directory's length and its living folders (the root left out).
const T_META: u32 = 1;
const T_POS: u32 = 2;
const T_PARENT: u32 = 3;
const T_NAME: u32 = 4;
/// The folder counts per name: bitmap, rank per word, count per name present.
const T_NAMED_BITS: u32 = 5;
const T_NAMED_RANK: u32 = 6;
const T_NAMED_COUNTS: u32 = 7;

#[cfg(test)]
pub(crate) fn write_tree(base: &Base) -> Vec<u8> {
    tree_plan(base).into_vec()
}

/// A tree file, made as it is written.
pub(crate) fn tree_plan(base: &Base) -> Plan<'_> {
    tree_plan_of(&base.tree.dir)
}

/// `tree_plan` of a base whose directory is `dir`.
pub(crate) fn tree_plan_of(dir: &Directory) -> Plan<'_> {
    let named = dir.frozen_named();
    let (bits, rank, counts, total) = named.frozen();
    let lens = [
        bits.len() as u64 * 8,
        rank.len() as u64 * 4,
        counts.len() as u64 * 4,
    ];
    let n = dir.entries().count();
    let mut b = Plan::new(Kind::Tree);
    b.owned(T_META, u64_bytes(&[n as u64, total]))
        .u64_iter(T_POS, n, dir.entries().map(|e| e.pos))
        .u32_iter(T_PARENT, n, dir.entries().map(|e| e.parent))
        .u32_iter(T_NAME, n, dir.entries().map(|e| e.name));
    let slots = vec![
        b.reserve(T_NAMED_BITS, lens[0]),
        b.reserve(T_NAMED_RANK, lens[1]),
        b.reserve(T_NAMED_COUNTS, lens[2]),
    ];
    // The counts are recounted when they have changes: the job holds them.
    b.job(slots, move |s| {
        let (bits, rank, counts, _) = named.frozen();
        s.put_u64s(0, bits)?;
        s.put_u32s(1, rank)?;
        s.put_u32s(2, counts)
    });
    b
}

/// The directory a tree file holds, of `ids` IDs, in chunks of `chunk`, packed with `packed`.
/// Its pages are checked and its counts' shape; where each folder is, `Base::from_saved`
/// checks.
pub(crate) fn read_tree(
    mut r: Reader,
    ids: u32,
    chunk: usize,
    packed: bool,
) -> Result<Directory, Bad> {
    let meta = r.u64s(T_META)?;
    let &[len, total] = meta.as_slice() else {
        return Err("the tree's header has the wrong length".into());
    };
    let (pos, parent, name) = (r.u64s(T_POS)?, r.u32s(T_PARENT)?, r.u32s(T_NAME)?);
    if len != ids as u64
        || pos.len() as u64 != len
        || parent.len() != pos.len()
        || name.len() != pos.len()
    {
        return Err("the directory's columns differ in length".into());
    }
    // The packed records tell a free ID by its place alone.
    if let Some(id) = pos
        .iter()
        .position(|&p| p != FREE && place_of(p) == place_of(FREE))
    {
        return Err(format!("folder {id} is in no place there is"));
    }
    let named = crate::tree::FolderNames::from_saved(
        r.u64s(T_NAMED_BITS)?,
        r.u32s(T_NAMED_RANK)?,
        r.u32s(T_NAMED_COUNTS)?,
        total,
    )?;
    r.finish()?;
    let entry = |k: usize| DirEntry {
        pos: pos[k],
        parent: parent[k],
        name: name[k],
    };
    if packed {
        return Ok(Directory::from_saved_packed(pos.len(), entry, chunk, named));
    }
    let entries = (0..pos.len()).map(entry).collect();
    Ok(Directory::from_saved(entries, chunk, named))
}

// ---- manifest ----

const M_IDENTITY: u32 = 1;
/// names generation, delta version, first log, folder IDs, next generation
const M_META: u32 = 2;
const M_SEGMENTS: u32 = 3;
const M_OPTIONS: u32 = 4;
/// The optional attributes kept (`AttrSet::bits`), one word; only when there are any, so an
/// index that keeps none has the manifest it had before they existed.
const M_ATTRS: u32 = 5;
/// The number of the tree file.
const M_TREE: u32 = 6;

/// Which files make the current state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Manifest {
    pub(crate) identity: Vec<u8>,
    /// The generation of the names file: that of the name index it was written for.
    pub(crate) names: u64,
    pub(crate) segments: Vec<u64>,
    /// The number of the tree file: that of the base it was written for.
    pub(crate) tree: u64,
    /// The version of the delta file, which is the version of the state saved.
    pub(crate) version: u64,
    /// The first log file holding batches after `version`.
    pub(crate) log_first: u64,
    pub(crate) folder_ids: u32,
    pub(crate) next_generation: u64,
    pub(crate) opt: BuildOptions,
}

fn opt_words(o: &BuildOptions) -> Vec<u64> {
    [
        o.segment_rows,
        o.block_rows,
        o.bitmap_rows,
        o.dir_chunk,
        o.leaf_pieces,
        o.name_chunk_bytes,
        o.count_chunk,
    ]
    .iter()
    .map(|&x| x as u64)
    .collect()
}

pub(crate) fn write_manifest(m: &Manifest) -> Vec<u8> {
    let mut b = Builder::new(Kind::Manifest);
    b.bytes(M_IDENTITY, m.identity.clone())
        .u64s(
            M_META,
            &[
                m.names,
                m.version,
                m.log_first,
                m.folder_ids as u64,
                m.next_generation,
            ],
        )
        .u64s(M_SEGMENTS, &m.segments)
        .u64s(M_OPTIONS, &opt_words(&m.opt));
    if !m.opt.attrs.is_empty() {
        b.u64s(M_ATTRS, &[m.opt.attrs.bits() as u64]);
    }
    b.u64s(M_TREE, &[m.tree]);
    b.finish()
}

pub(crate) fn read_manifest(file: &[u8]) -> Result<Manifest, Bad> {
    let p = Parsed::parse(file, Kind::Manifest)?;
    let meta = p.u64s(M_META)?;
    let &[names, version, log_first, folder_ids, next_generation] = meta.as_slice() else {
        return Err("the manifest's header has the wrong length".into());
    };
    let o = p.u64s(M_OPTIONS)?;
    let &[segment_rows, block_rows, bitmap_rows, dir_chunk, leaf_pieces, name_chunk_bytes, count_chunk] =
        o.as_slice()
    else {
        return Err("the manifest's options have the wrong length".into());
    };
    // Absent means none; present, it names at least one attribute and only known ones, so
    // that each set has one encoding.
    let attrs = if p.has(M_ATTRS) {
        match p.u64s(M_ATTRS)?.as_slice() {
            &[bits] => u8::try_from(bits)
                .ok()
                .and_then(AttrSet::from_bits)
                .filter(|a| !a.is_empty())
                .ok_or("the manifest's attributes are not a set of attributes")?,
            _ => return Err("the manifest's attributes have the wrong length".into()),
        }
    } else {
        AttrSet::EMPTY
    };
    let small = |x: u64| usize::try_from(x).ok().filter(|&x| x <= u32::MAX as usize);
    let opt = (|| {
        Some(BuildOptions {
            segment_rows: small(segment_rows)?,
            block_rows: small(block_rows)?,
            bitmap_rows: small(bitmap_rows)?,
            dir_chunk: small(dir_chunk)?,
            leaf_pieces: small(leaf_pieces)?,
            name_chunk_bytes: small(name_chunk_bytes)?,
            count_chunk: small(count_chunk)?,
            plain_name_sort: false,
            attrs,
            // Not saved: whoever opens the index chooses (`StoreOptions::packed`).
            packed: false,
        })
    })()
    .ok_or("an option in the manifest is out of range")?;
    // The tree and the segments are read with these sizes before `Base::from_saved` sees them.
    if !opt.sizes_hold_something() {
        return Err("a size in the manifest's options is too small".into());
    }
    if folder_ids > MAX_IDS {
        return Err("the manifest claims more folder IDs than are read".into());
    }
    let &[tree] = p.u64s(M_TREE)?.as_slice() else {
        return Err("the manifest's tree has the wrong length".into());
    };
    Ok(Manifest {
        identity: p.bytes(M_IDENTITY)?.to_vec(),
        names,
        segments: p.u64s(M_SEGMENTS)?,
        tree,
        version,
        log_first,
        folder_ids: folder_ids as u32,
        next_generation,
        opt,
    })
}

// ---- delta-V ----

const D_META: u32 = 1; // version, directory length
const D_DIR_IDS: u32 = 2;
const D_DIR_POS: u32 = 3;
const D_DIR_PARENT: u32 = 4;
const D_DIR_NAME: u32 = 5;
const D_PIECE_POS: u32 = 6;
const D_PIECE_LEN: u32 = 7;
const D_PIECE_ROWS: u32 = 8;
const D_NEW_FOLDERS: u32 = 9;
const D_DEAD: u32 = 10; // segment << 32 | row
const D_RUN_PARENT: u32 = 11;
const D_RUN_NAME: u32 = 12;
const D_RUN_FLAGS: u32 = 13;
const D_RUN_SIZE: u32 = 14;
const D_RUN_MODIFIED: u32 = 15; // biased
const D_RUN_FOLDER: u32 = 16;
const D_NEW_NAMES: u32 = 17;
const D_WEIGHT_IDS: u32 = 18;
const D_WEIGHTS: u32 = 19;
/// The client's mark (`Snapshot::mark`); absent when there is none. Older readers ignore it.
const D_MARK: u32 = 20;
/// The run's optional columns, at `Attr::optional`, in the stored form (created and accessed
/// biased); written only when the index keeps the attribute.
const D_RUN_CREATED: u32 = 21;
const D_RUN_ACCESSED: u32 = 22;
const D_RUN_OWNER: u32 = 23;
const D_RUN_EXTRA: [u32; 3] = [D_RUN_CREATED, D_RUN_ACCESSED, D_RUN_OWNER];
/// When the client last listed each folder itself, and its last full listing
/// (`ListedTimes::to_words`); absent when there are none. Older readers ignore it, and a file
/// without it reads as no times, which only means listing again.
const D_LISTED: u32 = 24;

/// The weight of every name in `s`, by ID: the dictionary's names, then the new names.
pub(crate) fn write_delta(s: &Snapshot) -> Vec<u8> {
    let fresh = Snapshot::new(s.base.clone());
    // Directory entries that differ from the base's.
    let (mut ids, mut dpos, mut dpar, mut dname) = (vec![], vec![], vec![], vec![]);
    let len = s.tree.dir.ids();
    for id in 0..len {
        let e = s.tree.dir.raw(id).expect("an ID below the length");
        let was = fresh.tree.dir.raw(id);
        if was.unwrap_or(DirEntry::FREE) != e {
            ids.push(id);
            dpos.push(e.pos);
            dpar.push(e.parent);
            dname.push(e.name);
        }
    }
    let pieces: Vec<Piece> = s.tree.order.iter().collect();
    let new_folders: Vec<u32> = s.tree.new_folders.iter().copied().collect();
    let mut dead = Vec::new();
    for (k, bits) in s.dead.iter().enumerate() {
        dead.extend(bits.ones().into_iter().map(|r| (k as u64) << 32 | r as u64));
    }
    let mut rows: Vec<RunRow> = Vec::new();
    for (run, bits) in &s.runs {
        rows.extend((0..run.len()).filter(|&i| !bits.get(i)).map(|i| run.row(i)));
    }
    let first_new = fresh.names.len();
    let new_names = names_bytes((first_new..s.names.len()).map(|k| {
        let id = s.names.first + k;
        s.names.name(id).to_vec()
    }));
    // The entry counts that differ from the base's, compared name by name: never a table of
    // every name's count (two of them, at 4 bytes a name).
    let (mut wid, mut wv) = (vec![], vec![]);
    let (dict, fdict) = (s.base.names.dictionary(), fresh.base.names.dictionary());
    let n_fresh = fdict.names() as u32 + fresh.names.len();
    for id in 0..dict.names() as u32 + s.names.len() {
        let w = s.counts.weight(dict, id);
        let was = if id < n_fresh {
            fresh.counts.weight(fdict, id)
        } else {
            0
        };
        if was != w {
            wid.push(id);
            wv.push(w);
        }
    }
    let listed = s.listed.to_words();
    let delta = Delta {
        ids: &ids,
        entries: (&dpos, &dpar, &dname),
        new_folders: &new_folders,
        dead: &dead,
        rows: &rows,
        new_names,
        weights: (&wid, &wv),
        mark: s.mark.as_deref(),
        listed: &listed,
    };
    delta.write(s.version, len, &pieces, s.base.opt.attrs)
}

/// What a delta file holds of a snapshot's changes: nothing by default.
#[derive(Default)]
struct Delta<'a> {
    /// The directory entries that differ from the base's: IDs, then position, parent and name.
    ids: &'a [u32],
    entries: (&'a [u64], &'a [u32], &'a [u32]),
    new_folders: &'a [u32],
    dead: &'a [u64],
    /// The living rows of the runs.
    rows: &'a [RunRow],
    new_names: Vec<u8>,
    /// The names whose entry counts differ from the base's, and those counts.
    weights: (&'a [u32], &'a [u32]),
    mark: Option<&'a [u8]>,
    listed: &'a [u32],
}

impl Delta<'_> {
    /// The file: these changes in version `version` of an index that keeps `attrs`, whose
    /// directory has `ids` IDs and whose order is `pieces`.
    fn write(self, version: u64, ids: u32, pieces: &[Piece], attrs: AttrSet) -> Vec<u8> {
        fn of<T, V>(v: &[T], f: impl Fn(&T) -> V) -> Vec<V> {
            v.iter().map(f).collect()
        }
        let rows = self.rows;
        let mut b = Builder::new(Kind::Delta);
        b.u64s(D_META, &[version, ids as u64])
            .u32s(D_DIR_IDS, self.ids)
            .u64s(D_DIR_POS, self.entries.0)
            .u32s(D_DIR_PARENT, self.entries.1)
            .u32s(D_DIR_NAME, self.entries.2)
            .u64s(D_PIECE_POS, &of(pieces, |p| p.pos))
            .u32s(D_PIECE_LEN, &of(pieces, |p| p.len))
            .u32s(D_PIECE_ROWS, &of(pieces, |p| p.rows))
            .u32s(D_NEW_FOLDERS, self.new_folders)
            .u64s(D_DEAD, self.dead)
            .u64s(D_RUN_PARENT, &of(rows, |r| r.parent))
            .u32s(D_RUN_NAME, &of(rows, |r| r.name))
            // A row's attribute flags are already only those its index keeps.
            .bytes(
                D_RUN_FLAGS,
                of(rows, |r| {
                    (if r.is_dir { FLAG_DIR } else { 0 }) | r.extra.flags
                }),
            )
            .u64s(D_RUN_SIZE, &of(rows, |r| r.size))
            .u64s(D_RUN_MODIFIED, &of(rows, |r| bias(r.modified)))
            .u32s(D_RUN_FOLDER, &of(rows, |r| r.folder))
            .bytes(D_NEW_NAMES, self.new_names)
            .u32s(D_WEIGHT_IDS, self.weights.0)
            .u32s(D_WEIGHTS, self.weights.1);
        if let Some(m) = self.mark {
            b.bytes(D_MARK, m.to_vec());
        }
        if !self.listed.is_empty() {
            b.u32s(D_LISTED, self.listed);
        }
        for (attr, id) in Attr::OPTIONAL.into_iter().zip(D_RUN_EXTRA) {
            if attrs.contains(attr.needs()) {
                b.u64s(id, &of(rows, |r| r.extra.stored(attr)));
            }
        }
        b.finish()
    }
}

/// `write_delta` of a snapshot with no changes (`Snapshot::new`) of version `version` over a
/// base of options `opt` whose directory has `ids` IDs and whose segments are `pieces`, in
/// order: for a store written without the base in memory (`Store::create_first`).
pub(crate) fn fresh_delta(version: u64, ids: u32, pieces: &[Piece], opt: &BuildOptions) -> Vec<u8> {
    Delta::default().write(version, ids, pieces, opt.attrs)
}

/// The snapshot a delta file describes over `base`, checked as it is read only so far as
/// reading needs: the audit checks it whole (`validate_loaded`). May panic on damage the
/// checks before construction do not catch; the caller runs it under `catch_unwind`.
pub(crate) fn read_delta(file: &[u8], base: Arc<Base>, id_limit: u64) -> Result<Snapshot, Bad> {
    let p = Parsed::parse(file, Kind::Delta)?;
    let meta = p.u64s(D_META)?;
    let &[version, dir_len] = meta.as_slice() else {
        return Err("the delta's header has the wrong length".into());
    };
    let opt = base.opt;
    let mut s = Snapshot::new(base);
    let base = s.base.clone();
    let dict = base.names.dictionary();

    // New names, in ID order after those a fresh snapshot has.
    let new_bytes = p.bytes(D_NEW_NAMES)?;
    for name in split_names(new_bytes)? {
        if dict.find(name).is_some() || s.names.find(name).is_some() {
            return Err("a new name is already a name".into());
        }
        s.names.add(name, dict, base.names.extensions());
    }
    s.names.settle();
    let names_total = dict.names() as u64 + s.names.len() as u64;

    // The directory.
    if dir_len > MAX_IDS.min(id_limit) || dir_len < s.tree.dir.ids() as u64 {
        return Err("the directory's length is out of range".into());
    }
    if dir_len > s.tree.dir.ids() as u64 {
        s.tree.dir.set(dir_len as u32 - 1, DirEntry::FREE);
    }
    let ids = p.u32s(D_DIR_IDS)?;
    let dpos = p.u64s(D_DIR_POS)?;
    let dpar = p.u32s(D_DIR_PARENT)?;
    let dname = p.u32s(D_DIR_NAME)?;
    if dpos.len() != ids.len() || dpar.len() != ids.len() || dname.len() != ids.len() {
        return Err("the directory's columns differ in length".into());
    }
    for k in 0..ids.len() {
        if ids[k] as u64 >= dir_len {
            return Err("a directory entry is past the directory's length".into());
        }
        let e = DirEntry {
            pos: dpos[k],
            parent: dpar[k],
            name: dname[k],
        };
        if e != DirEntry::FREE && e.name as u64 >= names_total && e.parent != crate::tree::NONE {
            return Err("a folder's name is not a name".into());
        }
        s.tree.dir.set(ids[k], e);
    }
    // The folder counts per name of the type-class tables, from the entries just read.
    let folder_net = s.tree.dir.take_journal();
    if folder_net.iter().any(|&(id, _)| id as u64 >= names_total) {
        return Err("a folder's name is not a name".into());
    }
    let names = AllNames {
        base: &base.names,
        new: &s.names,
    };
    s.counts.apply_folders(&folder_net, &names);

    // The order map and the new-folder table.
    let pp = p.u64s(D_PIECE_POS)?;
    let pl = p.u32s(D_PIECE_LEN)?;
    let pr = p.u32s(D_PIECE_ROWS)?;
    if pl.len() != pp.len() || pr.len() != pp.len() || pp.is_empty() {
        return Err("the order map's columns differ in length".into());
    }
    let pieces: Vec<Piece> = (0..pp.len())
        .map(|k| Piece {
            pos: pp[k],
            len: pl[k],
            rows: pr[k],
        })
        .collect();
    s.tree.order = OrderMap::new(pieces, opt.leaf_pieces);
    let nf = p.u32s(D_NEW_FOLDERS)?;
    if nf.iter().any(|&id| id as u64 >= dir_len) {
        return Err("the new-folder table names an ID past the directory".into());
    }
    s.tree.new_folders = Chunked::from_vec(nf, opt.dir_chunk);

    // Dead base rows.
    for d in p.u64s(D_DEAD)? {
        let (seg, row) = ((d >> 32) as usize, d as u32);
        match s.dead.get_mut(seg) {
            Some(bits) if row < bits.len() => {
                bits.set(row);
            }
            _ => return Err("a dead row is past its segment".into()),
        }
    }

    // The run.
    let parent = p.u64s(D_RUN_PARENT)?;
    let name = p.u32s(D_RUN_NAME)?;
    let flags = p.bytes(D_RUN_FLAGS)?;
    let size = p.u64s(D_RUN_SIZE)?;
    let modified = p.u64s(D_RUN_MODIFIED)?;
    let folder = p.u32s(D_RUN_FOLDER)?;
    let mut extra: Optional<Vec<u64>> = Default::default();
    for ((attr, id), out) in Attr::OPTIONAL.into_iter().zip(D_RUN_EXTRA).zip(&mut extra) {
        if opt.attrs.contains(attr.needs()) {
            *out = Some(p.u64s(id)?);
        } else if p.has(id) {
            return Err(format!(
                "the run has a {attr:?} column its index does not keep"
            ));
        }
    }
    let n = parent.len();
    if [
        name.len(),
        flags.len(),
        size.len(),
        modified.len(),
        folder.len(),
    ]
    .into_iter()
    .chain(extra.iter().flatten().map(Vec::len))
    .any(|l| l != n)
        || n >= u32::MAX as usize
    {
        return Err("the run's columns differ in length".into());
    }
    let allowed = FLAG_DIR | opt.attrs.flag_bits();
    if name.iter().any(|&id| id as u64 >= names_total) || flags.iter().any(|&f| f & !allowed != 0) {
        return Err("a run row has an unknown name or flag".into());
    }
    let owner = Attr::Owner.optional().expect("an optional attribute");
    if extra[owner].iter().flatten().any(|&v| v > u32::MAX as u64) {
        return Err("a run row's owner is past the largest user ID".into());
    }
    if n > 0 {
        let rows: Vec<RunRow> = (0..n)
            .map(|i| RunRow {
                parent: parent[i],
                name: name[i],
                is_dir: flags[i] & FLAG_DIR != 0,
                size: size[i],
                modified: unbias(modified[i]),
                folder: folder[i],
                extra: Attrs::of_row(flags[i], |k| extra[k].as_ref().map(|v| v[i])),
            })
            .collect();
        let names = &s.names;
        let run = Run::build(rows, &|id| names.rank(id), opt.block_rows, opt.attrs);
        let bits = Bits::new(run.len(), opt.bitmap_rows);
        s.runs.push((Arc::new(run), bits));
    }

    // Entry counts, as net changes from a fresh snapshot's.
    let wid = p.u32s(D_WEIGHT_IDS)?;
    let wv = p.u32s(D_WEIGHTS)?;
    if wid.len() != wv.len() || wid.iter().any(|&id| id as u64 >= names_total) {
        return Err("an entry count names no name".into());
    }
    if wid.windows(2).any(|w| w[0] >= w[1]) {
        return Err("entry counts are not in ID order".into());
    }
    let net: Vec<(u32, i64)> = wid
        .iter()
        .zip(&wv)
        .map(|(&id, &w)| (id, w as i64 - s.counts.weight(dict, id) as i64))
        .collect();
    let names = AllNames {
        base: &base.names,
        new: &s.names,
    };
    s.counts.apply(&net, &names);
    s.version = version;
    if let Ok(m) = p.bytes(D_MARK) {
        if m.len() > crate::writer::MAX_MARK {
            return Err("the mark is too long".into());
        }
        s.mark = Some(Arc::from(m));
    }
    if p.has(D_LISTED) {
        let dir = &s.tree.dir;
        s.listed = ListedTimes::from_words(&p.u32s(D_LISTED)?, dir.ids(), |f| {
            dir.get(f).is_some_and(|e| e.exists())
        })?;
    }
    Ok(s)
}
