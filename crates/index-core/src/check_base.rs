//! The executable definition of a well-formed base: its segments, its folder tree and its
//! name counts.

use crate::attr::Attr;
use crate::base::{Base, BuildOptions, Layout, Segment, FLAG_DIR, ROOT};
use crate::check_names::validate;
use crate::delta::dict_rank;
use crate::postings::Postings;
use crate::tree::{number_of, place_of, FolderId, NEW, NONE};

/// Check every invariant of a base. Returns the first violation found.
/// The numbers in the comments name the invariants, here and in `validate_snapshot`.
pub fn validate_base(base: &Base) -> Result<(), String> {
    validate(&base.names)?;
    let dict = base.names.dictionary();
    let names = dict.names();
    let segs = &base.segments;
    if segs.is_empty() || base.opt.segment_rows == 0 || base.opt.block_rows == 0 {
        return Err("a base has at least one segment and non-zero sizes".to_string());
    }
    let mut carried = vec![0u32; names];
    let mut rows = 0u64;
    for (s, seg) in segs.iter().enumerate() {
        // Name order is checked after the counts, below.
        check_segment(seg, &base.opt, &|_| None, true).map_err(|e| format!("segment {s}: {e}"))?;
        if seg.name_bound as usize != names {
            return Err(format!("segment {s} has a name ID past the dictionary"));
        }
        // Each segment was closed at the first folder boundary where it held enough rows.
        let (nf, n) = (seg.folder_ids.len(), seg.name_ids.len());
        let last = s + 1 == segs.len();
        let before_last_folder = seg.first_row.get(nf - 1) as usize;
        if (!last && n < base.opt.segment_rows) || before_last_folder >= base.opt.segment_rows {
            return Err(format!(
                "segment {s} was not cut at the first boundary allowed"
            ));
        }
        for &id in seg.name_ids.load().iter() {
            carried[id as usize] += 1;
        }
        rows += n as u64;
    }
    if rows != base.rows as u64 {
        return Err("the row count is not the rows of the segments".to_string());
    }
    // 5. Every name's entry count equals a recount.
    for (id, &n) in carried.iter().enumerate() {
        if n != dict.weight(id as u32) {
            return Err(format!("name {id}'s entry count does not equal a recount"));
        }
    }
    // 7. Within a folder's run, rows are in name order.
    for (s, seg) in segs.iter().enumerate() {
        check_name_order(seg, &seg.name_ids.load(), &|id| Some(dict_rank(id)))
            .map_err(|e| format!("segment {s}: {e}"))?;
    }
    check_tree(base.layout(), &base_children)?;
    base.tree.dir.check_named()?;
    if base.tree.order.rows() != base.rows as u64 {
        return Err("the order map does not cover every row".to_string());
    }
    Ok(())
}

/// Check the shape of a segment read from a file, the part of `check_segment` that keeps every
/// read in bounds, in time linear in its arrays and without decoding a column: its arrays
/// agree in length, its folder runs follow one another, its folder rows and name IDs are in
/// range, its columns are whole, and it has a column for exactly the optional attributes of
/// `opt.attrs`. Its list's shape is checked as it is read. The rest (column values, flags,
/// name order, the list against the name column) is the audit's.
pub(crate) fn check_segment_shape(seg: &Segment, opt: &BuildOptions) -> Result<(), String> {
    let block_rows = opt.block_rows;
    let nf = seg.folder_ids.len();
    let n = seg.name_ids.len();
    if nf == 0
        || seg.first_row.len() != nf + 1
        || seg.hint.len() != nf
        || seg.dir_rows.len() != seg.dir_ids.len()
    {
        return Err("the folder table's arrays have the wrong lengths".to_string());
    }
    if seg.first_row.get(0) != 0
        || seg
            .first_row
            .iter()
            .zip(seg.first_row.iter().skip(1))
            .any(|(a, b)| a > b)
        || seg.first_row.get(nf) as usize != n
    {
        return Err("folder runs do not start at row 0 and follow one another".to_string());
    }
    if seg.dir_rows.iter().any(|r| r as usize >= n) {
        return Err("a folder row is past the rows".to_string());
    }
    if seg.flags.len() != n {
        return Err("a column has the wrong length".to_string());
    }
    let columns = [Some(&seg.size), Some(&seg.modified)]
        .into_iter()
        .chain(seg.extra.iter().map(Option::as_ref));
    for col in columns.flatten() {
        if col.len() != n || col.block_rows() != block_rows {
            return Err("a column has the wrong length".to_string());
        }
        col.check_shape()?;
    }
    for (attr, col) in Attr::OPTIONAL.into_iter().zip(&seg.extra) {
        if col.is_some() != opt.attrs.contains(attr.needs()) {
            return Err(format!(
                "the {attr:?} column is there when not kept, or missing when kept"
            ));
        }
    }
    // Name IDs on disk are bounded as each page is read (`pager`).
    if seg
        .name_ids
        .ram()
        .is_some_and(|v| v.iter().any(|&id| id >= seg.name_bound))
    {
        return Err("a name ID is past the dictionary and the new names".to_string());
    }
    Ok(())
}

/// Check one segment on its own: its arrays agree in length, its folder runs follow one
/// another, its folder rows are its flagged rows, every name ID is below its bound and its list
/// is the inverse of its name column, every block header bounds its block, and each folder's
/// rows are in name order. It has a column for exactly the optional attributes of
/// `opt.attrs`, and flag bits only those they allow. `rank` orders names; where it gives `None`
/// for either of two neighbouring names, their order is not checked. The list is compared with
/// one rebuilt from the name column only when `postings` is set: reading a segment builds its
/// list from the column, so there it is the inverse by construction. Reads nothing out of
/// bounds, so it may be given a segment read from a file.
pub(crate) fn check_segment(
    seg: &Segment,
    opt: &BuildOptions,
    rank: &dyn Fn(u32) -> Option<u64>,
    postings: bool,
) -> Result<(), String> {
    // 1. Runs start at row 0, follow one another and end at the row count.
    check_segment_shape(seg, opt)?;
    let n = seg.name_ids.len();
    let allowed = FLAG_DIR | opt.attrs.flag_bits();
    if seg.flags.load().iter().any(|&flags| flags & !allowed != 0) {
        return Err("a row has an unknown flag bit".to_string());
    }
    for (attr, col) in Attr::OPTIONAL.into_iter().zip(&seg.extra) {
        let Some(c) = col else { continue };
        c.check().map_err(|e| format!("{attr:?}: {e}"))?;
        if attr == Attr::Owner
            && (0..n.div_ceil(opt.block_rows)).any(|b| c.block_range(b).1 > u32::MAX as u64)
        {
            return Err("an owner is past the largest user ID".to_string());
        }
    }
    // 1. The folder rows are exactly the rows flagged as folders.
    let flagged = (0..n as u32).filter(|&r| seg.flags.get(r as usize) & FLAG_DIR != 0);
    if !flagged.eq(seg.dir_rows.iter()) {
        return Err("the folder rows are not exactly the rows flagged as folders".to_string());
    }
    // 5. Every row's name ID is below the bound, and the list is the inverse of the column.
    // Name IDs on disk are read whole here, every page checked, none cached.
    let name_ids = seg.name_ids.load();
    if name_ids.iter().any(|&id| id >= seg.name_bound) {
        return Err("a name ID is past the dictionary and the new names".to_string());
    }
    if postings && seg.postings != Postings::build(&name_ids, seg.name_bound as usize) {
        return Err("the name-to-entries list is not the inverse of the name column".to_string());
    }
    // 8. Every block header bounds the values in its block.
    seg.size.check().map_err(|e| format!("size: {e}"))?;
    seg.modified
        .check()
        .map_err(|e| format!("modified time: {e}"))?;
    check_name_order(seg, &name_ids, rank)
}

/// Rule 7: within a folder's run, rows are in name order. `name_ids` is the segment's name
/// column, and `rank` orders names as `check_segment` says.
fn check_name_order(
    seg: &Segment,
    name_ids: &[u32],
    rank: &dyn Fn(u32) -> Option<u64>,
) -> Result<(), String> {
    for i in 0..seg.folder_ids.len() {
        let run = &name_ids[seg.first_row.get(i) as usize..seg.first_row.get(i + 1) as usize];
        let unordered = run.windows(2).any(|w| match (rank(w[0]), rank(w[1])) {
            (Some(a), Some(b)) => a >= b,
            _ => w[0] == w[1],
        });
        if unordered {
            return Err(format!(
                "folder {}'s children are not in name order",
                seg.folder_ids.get(i)
            ));
        }
    }
    Ok(())
}

/// A base folder's child folders: its folder rows, in name order.
pub(crate) fn base_children(layout: Layout<'_>, folder: FolderId) -> Vec<(FolderId, u32)> {
    let Some(e) = layout.tree.dir.get(folder) else {
        return Vec::new();
    };
    let Some((s, a, b)) = layout.run(e.pos) else {
        return Vec::new();
    };
    let seg = &layout.segs[s];
    let i = seg.dir_rows.below(a);
    let j = seg.dir_rows.below(b);
    (i..j)
        .map(|k| {
            (
                seg.dir_ids.get(k),
                seg.name_ids.get(seg.dir_rows.get(k) as usize),
            )
        })
        .collect()
}

/// A folder's child folders in name order, each with the name its row carries.
pub(crate) type ChildFolders<'a> = &'a dyn Fn(Layout<'_>, FolderId) -> Vec<(FolderId, u32)>;

/// Check the directory and the order map against the rows. `children` gives a folder's child
/// folders in name order, each with the name its row carries; it is the truth the directory
/// and the order map must agree with.
pub(crate) fn check_tree(layout: Layout<'_>, children: ChildFolders<'_>) -> Result<(), String> {
    let tree = layout.tree;
    let dir = &tree.dir;
    tree.order.check()?;
    // 2. The directory is the inverse of the IDs at every position in the order map.
    for piece in tree.order.iter() {
        let rows: u64 = match place_of(piece.pos) {
            NEW => 0,
            s => {
                let Some(seg) = layout.segs.get(s as usize) else {
                    return Err("an order-map piece names a segment that does not exist".into());
                };
                let a = number_of(piece.pos) as usize;
                let b = a + piece.len as usize;
                if b > seg.folder_ids.len() {
                    return Err("an order-map piece runs past its segment".to_string());
                }
                (seg.first_row.get(b) - seg.first_row.get(a)) as u64
            }
        };
        if piece.rows as u64 != rows {
            return Err("an order-map piece has the wrong number of base rows".to_string());
        }
        for k in 0..piece.len as u64 {
            let p = piece.pos + k;
            if place_of(p) == NEW && number_of(p) as usize >= tree.new_folders.len() {
                return Err("an order-map piece runs past the new-folder table".to_string());
            }
            let id = layout.id_at(p);
            if dir.get(id).map(|e| e.pos) != Some(p) {
                return Err(format!(
                    "the directory does not name the position that holds folder {id}"
                ));
            }
        }
    }
    let living: Vec<FolderId> = (0..dir.ids()).filter(|&id| dir.get(id).is_some()).collect();
    if living.len() as u64 != tree.order.folders() {
        return Err("the directory and the order map do not hold the same folders".to_string());
    }
    // 3. Every directory entry agrees with the folder's own row, and 4. the order map lists
    // exactly the tree order rebuilt from scratch: depth first from the root, each folder's
    // child folders in name order. Each folder is reached through the one row that stands for
    // it, and its record must name that row's folder and name.
    match dir.get(ROOT) {
        Some(e) if e.parent == NONE && e.name == NONE => {}
        _ => return Err("the root's record is wrong".to_string()),
    }
    let mut seen = vec![false; dir.ids() as usize];
    let mut rebuilt: Vec<FolderId> = Vec::with_capacity(living.len());
    let mut stack: Vec<FolderId> = vec![ROOT];
    while let Some(f) = stack.pop() {
        if std::mem::replace(&mut seen[f as usize], true) {
            return Err(format!("folder {f} is reached twice from the root"));
        }
        rebuilt.push(f);
        let kids = children(layout, f);
        for &(c, name) in &kids {
            match dir.get(c) {
                Some(e) if e.parent == f && e.name == name => {}
                _ => {
                    return Err(format!(
                        "folder {c}'s record does not agree with the row that stands for it"
                    ))
                }
            }
        }
        stack.extend(kids.iter().rev().map(|&(c, _)| c));
    }
    if let Some(&lost) = living.iter().find(|&&id| !seen[id as usize]) {
        return Err(format!(
            "folder {lost}'s record does not agree with the row that stands for it: no row does"
        ));
    }
    let mapped = (0..tree.order.folders()).map(|p| layout.id_at(tree.order.at(p)));
    if !mapped.eq(rebuilt.iter().copied()) {
        return Err("the order map does not list the tree order rebuilt from the rows".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::tests::{cut, sample};
    use crate::tree::{pos, DirEntry, OrderMap, Piece};
    use std::sync::Arc;

    fn base(segment_rows: usize, block_rows: usize) -> Base {
        Base::build(&sample(), &cut(segment_rows, block_rows)).unwrap()
    }

    /// Make the lists agree again after the name column of segment 0 was changed by hand, so
    /// that a test reaches the check it is about.
    fn relist(b: &mut Base) {
        let names = b.names.dictionary().names();
        Arc::make_mut(&mut b.segments[0]).postings =
            Postings::build(&b.segments[0].name_ids.load(), names);
    }

    fn rejected(b: &Base, what: &str) {
        let err = validate_base(b).expect_err("the damage should be reported");
        assert!(err.contains(what), "expected {what:?} in {err:?}");
    }

    #[test]
    fn a_built_base_is_valid_however_it_is_cut() {
        for (segment_rows, block_rows) in [(1, 1), (1, 2), (4, 3), (7, 1), (1 << 20, 256)] {
            assert_eq!(validate_base(&base(segment_rows, block_rows)), Ok(()));
        }
    }

    #[test]
    fn a_fault_in_the_name_index_is_a_fault_in_the_base() {
        let mut b = base(100, 4);
        Arc::make_mut(&mut Arc::get_mut(&mut b.names).expect("not shared").counts).g1
            [b'd' as usize]
            .0 += 1;
        rejected(&b, "count table");
    }

    #[test]
    fn children_out_of_name_order_are_reported() {
        // Rows 3 and 4 are the root's main.rs and README, both files.
        let mut b = base(100, 4);
        Arc::make_mut(&mut b.segments[0])
            .name_ids
            .vec_mut()
            .swap(3, 4);
        relist(&mut b);
        rejected(&b, "name order");
    }

    #[test]
    fn a_list_that_is_not_the_inverse_of_the_name_column_is_reported() {
        let mut b = base(100, 4);
        Arc::make_mut(&mut b.segments[0])
            .postings
            .rows
            .vec_mut()
            .pop();
        rejected(&b, "inverse");

        let mut b = base(100, 4);
        Arc::make_mut(&mut b.segments[0])
            .postings
            .rows
            .vec_mut()
            .swap(0, 1);
        rejected(&b, "inverse");
    }

    #[test]
    fn a_name_id_past_the_dictionary_is_reported() {
        let mut b = base(100, 4);
        Arc::make_mut(&mut b.segments[0]).name_ids.vec_mut()[1] = 11;
        rejected(&b, "past the dictionary");
    }

    #[test]
    fn an_entry_count_that_is_not_a_recount_is_reported() {
        // Row 4, README, is renamed to lib.rs: the lists agree, the counts no longer do.
        let mut b = base(100, 4);
        Arc::make_mut(&mut b.segments[0]).name_ids.vec_mut()[4] = 6;
        relist(&mut b);
        rejected(&b, "entry count");
    }

    #[test]
    fn a_block_header_that_does_not_bound_its_block_is_reported() {
        let mut b = base(100, 4);
        Arc::make_mut(&mut b.segments[0]).size.mins[1] += 1;
        rejected(&b, "size");

        let mut b = base(100, 4);
        Arc::make_mut(&mut b.segments[0]).modified.maxs[2] += 1;
        rejected(&b, "modified time");
    }

    #[test]
    fn a_flag_bit_with_no_meaning_is_reported() {
        // Row 1 is Docs.zip, a file; row 0 is docs, a folder, which keeps its folder bit.
        for row in [0, 1] {
            let mut b = base(100, 4);
            Arc::make_mut(&mut b.segments[0]).flags.vec_mut()[row] |= 0x80;
            rejected(&b, "unknown flag");
        }
    }

    #[test]
    fn a_bit_set_in_the_unused_part_of_a_block_is_reported() {
        let mut b = base(100, 3);
        let column = &mut Arc::make_mut(&mut b.segments[0]).size;
        let len = column.len();
        // The first block whose values do not fill its last byte.
        let (blk, bits) = (0..column.widths.len())
            .map(|blk| (blk, 3.min(len - blk * 3) * column.widths[blk] as usize))
            .find(|&(_, bits)| bits % 8 != 0)
            .expect("a block with spare bits");
        column.data[column.offsets[blk] as usize + bits / 8] |= 0x80;
        rejected(&b, "rebuild");
    }

    #[test]
    fn a_column_whose_block_size_is_not_the_bases_is_reported() {
        let mut b = base(100, 4);
        b.opt.block_rows = 2;
        rejected(&b, "wrong length");
    }

    #[test]
    fn a_segment_cut_in_the_wrong_place_is_reported() {
        // Built with segments of at least 4 rows, then claimed to need 3: the second segment
        // should have been closed one folder earlier.
        let mut b = base(4, 3);
        b.opt.segment_rows = 3;
        rejected(&b, "first boundary");

        // Claimed to need 7: the first segment is too short.
        let mut b = base(4, 3);
        b.opt.segment_rows = 7;
        rejected(&b, "first boundary");

        let mut b = base(4, 3);
        b.segments.pop();
        rejected(&b, "row count");

        let mut b = base(4, 3);
        Arc::make_mut(&mut b.segments[0]).flags.vec_mut().pop();
        rejected(&b, "wrong length");
    }

    #[test]
    fn runs_that_do_not_start_at_row_0_or_follow_one_another_are_reported() {
        let mut b = base(100, 4);
        Arc::make_mut(&mut b.segments[0]).first_row.plain_mut()[0] = 1;
        rejected(&b, "row 0");

        let mut b = base(100, 4);
        Arc::make_mut(&mut b.segments[0]).first_row.plain_mut()[2] = 5;
        rejected(&b, "follow one another");

        let mut b = base(100, 4);
        Arc::make_mut(&mut b.segments[0]).hint.plain_mut().pop();
        rejected(&b, "wrong lengths");
    }

    #[test]
    fn folder_rows_that_are_not_the_flagged_rows_are_reported() {
        // Row 1 is Docs.zip, a file.
        let mut b = base(100, 4);
        Arc::make_mut(&mut b.segments[0]).flags.vec_mut()[1] = FLAG_DIR;
        rejected(&b, "flagged as folders");

        let mut b = base(100, 4);
        Arc::make_mut(&mut b.segments[0]).flags.vec_mut()[0] = 0;
        rejected(&b, "flagged as folders");
    }

    #[test]
    fn a_directory_entry_that_points_at_the_wrong_position_is_reported() {
        let mut b = base(100, 4);
        let mut e = b.tree.dir.get(2).unwrap();
        e.pos += 1;
        b.tree.dir.set(2, e);
        rejected(&b, "does not name the position");
    }

    #[test]
    fn two_ids_claiming_one_position_are_reported() {
        // A sixth ID that claims docs' position.
        let mut b = base(100, 4);
        let e = b.tree.dir.get(1).unwrap();
        b.tree.dir.set(5, e);
        rejected(&b, "same folders");
    }

    #[test]
    fn a_directory_entry_that_disagrees_with_the_folder_row_is_reported() {
        // docs is called src in its record.
        let mut b = base(100, 4);
        let mut e = b.tree.dir.get(1).unwrap();
        e.name = 9;
        b.tree.dir.set(1, e);
        rejected(&b, "does not agree with the row");

        // sub claims the root as its parent.
        let mut b = base(100, 4);
        let mut e = b.tree.dir.get(2).unwrap();
        e.parent = 0;
        b.tree.dir.set(2, e);
        rejected(&b, "does not agree with the row");

        let mut b = base(100, 4);
        let mut e = b.tree.dir.get(0).unwrap();
        e.name = 3;
        b.tree.dir.set(0, e);
        rejected(&b, "root");
    }

    #[test]
    fn an_order_map_that_is_not_the_tree_order_is_reported() {
        // Folders 0 | 1 | 2 | 3, 4 in four segments; the pieces of docs and its sub swapped.
        let mut b = base(1, 2);
        let mut pieces: Vec<Piece> = b.tree.order.iter().collect();
        assert_eq!(pieces.len(), 4);
        pieces.swap(1, 2);
        b.tree.order = OrderMap::new(pieces, 2);
        rejected(&b, "rebuilt");
    }

    #[test]
    fn a_folder_row_standing_for_no_folder_is_reported_without_a_panic() {
        // Docs.zip, row 1, made a folder row that stands for an ID nobody holds.
        let mut b = base(100, 4);
        Arc::make_mut(&mut b.segments[0]).flags.vec_mut()[1] = FLAG_DIR;
        Arc::make_mut(&mut b.segments[0]).dir_rows = vec![0, 1, 2, 5, 8].into();
        Arc::make_mut(&mut b.segments[0]).dir_ids = vec![1, 77, 3, 4, 2].into();
        rejected(&b, "folder 77's record does not agree");
    }

    #[test]
    fn a_piece_that_does_not_match_its_segment_is_reported() {
        let pieces_of = |b: &Base| -> Vec<Piece> { b.tree.order.iter().collect() };
        let mut b = base(4, 3);
        let mut pieces = pieces_of(&b);
        pieces[0].rows += 1;
        b.tree.order = OrderMap::new(pieces, 2);
        rejected(&b, "wrong number of base rows");

        let mut b = base(4, 3);
        let mut pieces = pieces_of(&b);
        pieces[2].len += 1;
        b.tree.order = OrderMap::new(pieces, 2);
        rejected(&b, "runs past its segment");

        let mut b = base(4, 3);
        let mut pieces = pieces_of(&b);
        pieces[2].pos = pos(9, 0);
        b.tree.order = OrderMap::new(pieces, 2);
        rejected(&b, "segment that does not exist");

        // A folder's record names a parent that does not exist.
        let mut b = base(100, 4);
        let mut e = b.tree.dir.get(2).unwrap();
        e.parent = 40;
        b.tree.dir.set(2, e);
        rejected(&b, "folder 2's record does not agree");
    }

    #[test]
    fn a_piece_left_behind_is_reported() {
        // A piece in the new-folder table for an ID that no row stands for.
        let mut b = base(100, 4);
        b.tree.new_folders.push(5);
        b.tree.dir.set(
            5,
            DirEntry {
                pos: pos(NEW, 0),
                parent: 0,
                name: 6,
            },
        );
        let mut pieces: Vec<Piece> = b.tree.order.iter().collect();
        pieces.push(Piece {
            pos: pos(NEW, 0),
            len: 1,
            rows: 0,
        });
        b.tree.order = OrderMap::new(pieces, 4);
        rejected(&b, "does not agree with the row");

        // A piece with no directory entry behind it.
        let mut b = base(100, 4);
        b.tree.new_folders.push(5);
        let mut pieces: Vec<Piece> = b.tree.order.iter().collect();
        pieces.push(Piece {
            pos: pos(NEW, 0),
            len: 1,
            rows: 0,
        });
        b.tree.order = OrderMap::new(pieces, 4);
        rejected(&b, "does not name the position");
    }
}
