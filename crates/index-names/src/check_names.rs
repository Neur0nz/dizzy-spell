//! The executable definition of a well-formed name index.

use crate::counts::CountTables;
use crate::dict::{BLOCK, PAD};
use crate::ext::Extensions;
use crate::fold::{cmp_folded, SEP};
use crate::search::NameIndex;
use crate::signature::Signatures;
use std::cmp::Ordering;

/// Check every invariant of a name index. Returns the first violation found.
pub fn validate(ix: &NameIndex) -> Result<(), String> {
    ix.dict.check_layout()?;
    // Compressed names are checked as the raw names they decode to, and the pages against
    // them. The decoded copy is held while this runs.
    let unpacked = ix.dict.unpacked();
    let d: &crate::dict::Dictionary = &unpacked;
    if let Some(c) = ix.dict.packed() {
        d.check_layout()?;
        c.check(d)?;
    }
    let names = d.names();
    let arena = d.arena();
    let len = d.len_bytes();

    // 1. The dictionary is strictly sorted with no duplicates.
    for id in 1..names as u32 {
        if cmp_folded(&d.name(id - 1), &d.name(id)) != Ordering::Less {
            return Err(format!("dictionary is not strictly sorted at name {id}"));
        }
    }

    // 2. The arena is exactly the names with their terminators, then separator padding.
    let mut pos = 0usize;
    for id in 0..names as u32 {
        let name = d.name(id);
        if name.is_empty() {
            return Err(format!("name {id} is empty"));
        }
        if name.contains(&SEP) {
            return Err(format!("name {id} contains the separator"));
        }
        if arena.get(pos..pos + name.len()) != Some(&name[..])
            || arena.get(pos + name.len()) != Some(&SEP)
        {
            return Err(format!("arena does not hold name {id} at byte {pos}"));
        }
        pos += name.len() + 1;
    }
    if pos != len {
        return Err(format!(
            "arena length is {len} but the names occupy {pos} bytes"
        ));
    }
    let blocks = d.blocks();
    if blocks != len.div_ceil(BLOCK) || arena.len() != blocks * BLOCK + PAD {
        return Err("arena is not padded to whole blocks plus the read-ahead margin".to_string());
    }
    if arena[len..].iter().any(|&b| b != SEP) {
        return Err("padding contains a byte that is not the separator".to_string());
    }
    let mut hist = [0u64; 256];
    for &b in &arena[..len] {
        if b != SEP {
            hist[crate::fold::fold_byte(b) as usize] += 1;
        }
    }
    if &hist != d.hist() {
        return Err("the byte counts do not equal a recount".to_string());
    }

    // 3. The rank table agrees with a recount, of its own so that a fault in `extend_rank` shows.
    let rank = d.rank();
    if rank.len() != blocks + 1 {
        return Err("rank table has the wrong length".to_string());
    }
    let mut acc = 0u32;
    for (blk, &r) in rank.iter().take(blocks).enumerate() {
        if r != acc {
            return Err(format!("rank table is wrong at block {blk}"));
        }
        acc += arena[blk * BLOCK..(blk + 1) * BLOCK]
            .iter()
            .filter(|&&b| b == SEP)
            .count() as u32;
    }
    if rank[blocks] != acc {
        return Err("rank table total is wrong".to_string());
    }

    // 4. Every window signature contains every trigram that starts in its window.
    if !ix.sig.covers(&Signatures::build(d)) {
        return Err(
            "a window signature is missing a trigram that starts in its window".to_string(),
        );
    }

    // 5. Every count-table entry equals a recount.
    if !ix.counts.same(&CountTables::build(d), d) {
        return Err("a count table entry does not equal a recount".to_string());
    }

    // The extension table and every name's extension ID equal a recomputation.
    if *ix.ext != Extensions::build(d) {
        return Err("the extension table does not equal a recomputation".to_string());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn index() -> NameIndex {
        NameIndex::build((0..3000).map(|i| {
            (
                format!("File{:05}.Txt", i * 31 % 5000).into_bytes(),
                1 + (i % 3) as u32,
            )
        }))
        .unwrap()
    }

    #[test]
    fn a_built_index_is_valid() {
        assert_eq!(validate(&index()), Ok(()));
        assert_eq!(validate(&NameIndex::build(Vec::new()).unwrap()), Ok(()));
    }

    #[test]
    fn a_wrong_count_is_reported() {
        let mut ix = index();
        Arc::make_mut(&mut ix.counts).g1[b'f' as usize].0 += 1;
        let err = validate(&ix).unwrap_err();
        assert!(err.contains("count table"), "{err}");
    }

    #[test]
    fn a_wrong_extension_id_is_reported() {
        // Every name here ends in `.Txt`, so there is one extension and every name has ID 0.
        let mut ix = index();
        assert_eq!(ix.ext.len(), 1);
        Arc::make_mut(&mut ix.ext).set_of_name(7, crate::ext::NO_EXT);
        let err = validate(&ix).unwrap_err();
        assert!(err.contains("extension"), "{err}");
    }

    #[test]
    fn a_missing_signature_bit_is_reported() {
        let mut ix = index();
        let i = ix.sig.slices.iter().position(|&w| w != 0).unwrap();
        Arc::make_mut(&mut ix.sig).slices[i] = 0;
        let err = validate(&ix).unwrap_err();
        assert!(err.contains("signature"), "{err}");
    }

    #[test]
    fn an_extra_signature_bit_is_allowed() {
        // extra bits only cost an unnecessary window scan; they never hide a match
        let mut ix = index();
        let i = ix.sig.slices.iter().position(|&w| w == 0).unwrap();
        Arc::make_mut(&mut ix.sig).slices[i] = 1;
        assert_eq!(validate(&ix), Ok(()));
    }
}
