//! The executable definition of a well-formed snapshot. The name index's and the base's are in
//! `check_names` and `check_base`.

use crate::check_base::{check_segment, check_tree};
use crate::delta::Counts;
use crate::fold::cmp_folded;
use crate::snapshot::Snapshot;
use crate::tree::NONE;
use std::cmp::Ordering;

/// Check every invariant of a snapshot beyond those of its base, which `validate_base` checks
/// once when the base is built. Returns the first violation found.
pub fn validate_snapshot(s: &Snapshot) -> Result<(), String> {
    check_snapshot(s, true)
}

/// `validate_snapshot` for a snapshot read back from files, without what reading already
/// guarantees: segments opening checked one by one (those holding only dictionary names, whose
/// order it could check), each postings list (built from its name column), and the count tables, which reading builds from the dictionary and
/// the entry counts, both checked here. Every check that keeps a damaged file from being
/// read out of bounds or giving a wrong answer stays.
pub(crate) fn validate_loaded(s: &Snapshot) -> Result<(), String> {
    check_snapshot(s, false)
}

fn check_snapshot(s: &Snapshot, full: bool) -> Result<(), String> {
    let view = s.view();
    let layout = view.layout();
    let dict = s.base.names.dictionary();
    // New names are all in their order, and every run is sorted in both orderings.
    if (0..s.names.len()).any(|k| !s.names.is_settled(s.names.first + k)) {
        return Err("a new name has no place in name order".to_string());
    }
    let rank = |n: u32| s.names.rank(n);
    if s.dead.len() != s.base.segments.len() {
        return Err("there is not one dead-row bitmap per segment".to_string());
    }
    for (i, (seg, dead)) in s.base.segments.iter().zip(&s.dead).enumerate() {
        if dead.len() != seg.rows() {
            return Err(format!(
                "segment {i}'s dead-row bitmap has the wrong length"
            ));
        }
        dead.check().map_err(|e| format!("segment {i}: {e}"))?;
        // A merge writes segments whose rows carry new names, so each is checked against the
        // names of this snapshot.
        if seg.name_bound > view.name_count() {
            return Err(format!("segment {i} has a name ID past the names"));
        }
        if full || seg.name_bound as usize > dict.names() {
            let names = &s.names;
            // Reading derives each list from its name column, so only a full check repeats it.
            check_segment(seg, &s.base.opt, &|id| Some(names.rank(id)), full)
                .map_err(|e| format!("segment {i}: {e}"))?;
        }
    }
    // A search over folders on disk takes the name of a folder's row from the base's own
    // directory, which lacks the folders a merge under way has not come to yet.
    for (i, (seg, dead)) in s.base.segments.iter().zip(&s.dead).enumerate() {
        let mut names = seg.name_ids.cursor();
        for (r, id) in seg.dir_rows.iter().zip(seg.dir_ids.iter()) {
            let said = s.base.tree.dir.get(id).filter(|_| !dead.get(r));
            if said.is_some_and(|e| e.name != names.get(r as usize)) {
                return Err(format!(
                    "the base's directory has another name for folder {id} than segment {i}"
                ));
            }
        }
    }
    // New names: in dictionary order, none a dictionary name, each with the right count of
    // dictionary names before it.
    let new: Vec<u32> = s.names.in_order().collect();
    for w in new.windows(2) {
        if cmp_folded(s.names.name(w[0]), s.names.name(w[1])) != Ordering::Less {
            return Err("the new names are not strictly in dictionary order".to_string());
        }
    }
    for &id in &new {
        let name = s.names.name(id);
        if dict.find(name).is_some() {
            return Err(format!("new name {id} is a dictionary name"));
        }
        if s.names.before(id) != crate::delta::dict_before(dict, name) {
            return Err(format!(
                "new name {id} has the wrong place among dictionary names"
            ));
        }
    }
    for (k, (run, _)) in s.runs.iter().enumerate() {
        if run.name.iter().any(|&n| n >= view.name_count()) {
            return Err(format!("run {k} has a name ID past the names"));
        }
        let mismatched = (0..run.len()).any(|i| run.is_dir(i) == (run.folder[i as usize] == NONE));
        if mismatched {
            return Err(format!(
                "run {k} has a row whose folder ID does not match its kind"
            ));
        }
    }
    // 2 to 4, 6, 7. The tree: the directory and the order map against the living folder rows.
    check_tree(layout, &|_, folder| view.living_child_folders(folder))?;
    // Reading counts the folders per name from the directory it reads, so only a snapshot
    // made in memory can disagree.
    if full {
        s.tree.dir.check_named()?;
    }
    for (k, (run, dead)) in s.runs.iter().enumerate() {
        // 8. Sorted in both orderings.
        run.check(&rank, s.base.opt.attrs)
            .map_err(|e| format!("run {k}: {e}"))?;
        // 9. Every dead bit refers to an existing row.
        if dead.len() != run.len() {
            return Err(format!("run {k}'s dead-row bitmap has the wrong length"));
        }
        dead.check().map_err(|e| format!("run {k}: {e}"))?;
    }
    // 6, 8. Every living row's parent is a living folder at the position the row names.
    let living_at = |p: u64| {
        s.tree.order.locate(p).is_some() && {
            let id = layout.id_at(p);
            s.tree.dir.get(id).is_some_and(|e| e.pos == p)
        }
    };
    let mut weights = vec![0u64; view.name_count() as usize];
    for (i, seg) in s.base.segments.iter().enumerate() {
        if s.dead[i].count() == 0 {
            // Every row lives, so the name-to-entries list holds the count, name by name. The
            // list is the inverse of the name column: reading builds it from the column, and a
            // full check compared the two above.
            seg.postings.add_counts(&mut weights);
            for f in 0..seg.folders() {
                let (a, b) = (
                    seg.first_row.get(f as usize),
                    seg.first_row.get(f as usize + 1),
                );
                if a < b && !living_at(crate::tree::pos(i as u32, f)) {
                    return Err(format!(
                        "segment {i} has a living row in a folder that does not exist"
                    ));
                }
            }
            continue;
        }
        for f in 0..seg.folders() {
            let (a, b) = (
                seg.first_row.get(f as usize),
                seg.first_row.get(f as usize + 1),
            );
            let living = (a..b).filter(|&r| !s.dead[i].get(r));
            let mut any = false;
            for r in living {
                any = true;
                weights[seg.name_ids.get(r as usize) as usize] += 1;
            }
            if any && !living_at(crate::tree::pos(i as u32, f)) {
                return Err(format!(
                    "segment {i} has a living row in a folder that does not exist"
                ));
            }
        }
    }
    for (k, (run, dead)) in s.runs.iter().enumerate() {
        for r in 0..run.len() {
            if dead.get(r) {
                continue;
            }
            if !living_at(run.parent[r as usize]) {
                return Err(format!(
                    "run {k} has a living row in a folder that does not exist"
                ));
            }
            weights[run.name[r as usize] as usize] += 1;
        }
    }
    // 5. No two living rows have the same parent and name. A folder's base rows are in strict
    // name order (checked for each segment), so only a folder with rows in a run can break it.
    for id in 0..s.tree.dir.ids() {
        let Some(e) = s.tree.dir.get(id) else {
            continue;
        };
        if s.runs.iter().all(|(run, _)| run.rows_of(e.pos).is_empty()) {
            continue;
        }
        let rows = s.living_rows(id);
        if rows.windows(2).any(|w| w[0].0 == w[1].0) {
            return Err(format!("folder {id} has two living rows with one name"));
        }
    }
    // 9. Every count equals a recount over the living rows.
    for (id, &w) in weights.iter().enumerate() {
        if s.counts.weight(dict, id as u32) as u64 != w {
            return Err(format!("name {id}'s entry count does not equal a recount"));
        }
    }
    if full {
        // 10. Every folder's total, when counted, equals a sum over the files beneath it.
        if let Some(sizes) = &s.sizes {
            for (id, want) in crate::sizes::recount(&view) {
                if sizes.get(id) != want {
                    return Err(format!(
                        "folder {id}'s total size {} does not equal a recount {want}",
                        sizes.get(id)
                    ));
                }
            }
        }
        let recount = Counts::recount(
            (0..view.name_count()).map(|id| (view.name(id).to_vec(), weights[id as usize])),
        );
        if s.counts.tables(&s.base.names) != recount {
            return Err("a count table entry does not equal a recount".to_string());
        }
        // The type-class tables, once built, against the names, entries and folders.
        if s.counts.classes.built() {
            let recount = crate::classes::ClassCounts::recount((0..view.name_count()).map(|id| {
                (
                    view.name(id).to_vec(),
                    weights[id as usize],
                    s.tree.dir.folders_named(id) as u64,
                )
            }));
            let wrong =
                (0..recount.len()).find(|&k| s.counts.classes.lookup(k) != Some(recount[k]));
            if let Some(k) = wrong {
                return Err(format!(
                    "the type-class table's key {k} does not equal a recount"
                ));
            }
        }
    }
    let mut exts = vec![(0u64, 0u64); s.names.ext_count() as usize];
    for (id, &w) in weights.iter().enumerate() {
        let e = view.ext_of(id as u32);
        if e != crate::ext::NO_EXT && e as usize >= exts.len() {
            return Err(format!("name {id} has an extension ID past the extensions"));
        }
        if w > 0 && e != crate::ext::NO_EXT {
            exts[e as usize].0 += 1;
            exts[e as usize].1 += w;
        }
    }
    for (e, &want) in exts.iter().enumerate() {
        if s.counts.ext_count(e as u32) != want {
            return Err(format!("extension {e}'s counts do not equal a recount"));
        }
    }
    Ok(())
}
