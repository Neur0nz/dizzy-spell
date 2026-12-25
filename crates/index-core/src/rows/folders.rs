//! The folders beneath chains of folder words, exactly and loosely.

use super::names::names_holding;
use super::query::RowOptions;
use crate::chunks::IdSet;
use crate::error::QueryError;
use crate::fold::{fold_byte, fold_name, Fold};
use crate::view::View;
use crate::within::{Chain, ChainNames, FolderSet};

/// The folders that complete every chain of folder words (see `within`). Each word is compared
/// with folder names as `fold` says, as a query's `text` is with names: contained in the name,
/// or for a chain of whole names (`Chain::whole`) equal to it once both are folded.
pub(crate) fn folder_set(
    view: &View<'_>,
    chains: &[Chain<'_>],
    fold: Fold,
    opt: &RowOptions,
) -> Result<FolderSet, QueryError> {
    let mut found: Vec<ChainNames> = Vec::with_capacity(chains.len());
    for chain in chains {
        let mut words = Vec::with_capacity(chain.words.len());
        for (i, &word) in chain.words.iter().enumerate() {
            words.push(chain_word_names(view, chain, i, word, fold, opt)?);
        }
        found.push(ChainNames {
            words,
            whole: chain.whole,
        });
    }
    Ok(crate::within::build(view, &found))
}

/// The names with a living entry that match word `i` of `chain`, or another name it stands for
/// (`Chain::also`).
fn chain_word_names(
    view: &View<'_>,
    chain: &Chain<'_>,
    i: usize,
    word: &[u8],
    fold: Fold,
    opt: &RowOptions,
) -> Result<IdSet, QueryError> {
    let mut names = folder_word_names(view, word, chain.whole, fold, opt)?;
    for &(_, other) in chain.also.iter().filter(|&&(at, _)| at == i) {
        names.union(&folder_word_names(view, other, chain.whole, fold, opt)?);
    }
    Ok(names)
}

/// The names that hold `word` (`whole`: that are `word`, as folded) and have a living entry.
fn folder_word_names(
    view: &View<'_>,
    word: &[u8],
    whole: bool,
    fold: Fold,
    opt: &RowOptions,
) -> Result<IdSet, QueryError> {
    // A name pasted with its direction mark is the name without it.
    let word = &*crate::fold::without_direction_controls(word);
    let mut ids = names_holding(view, word, fold, opt)?;
    if whole {
        // Of the names that contain the word, those that are nothing else. An ASCII name
        // folds to as many bytes as it has, so most are told by length alone.
        let want = fold_name(word, fold);
        let mut folded = Vec::new();
        ids.retain(|&id| {
            let name = view.name(id);
            if name.is_ascii() {
                return name.len() == want.len()
                    && name.iter().zip(&want).all(|(&a, &b)| fold_byte(a) == b);
            }
            folded.clear();
            crate::fold::fold_into(&name, fold, &mut folded);
            crate::fold::without_direction_controls(&folded) == want
        });
    }
    Ok(ids.into_iter().collect())
}

/// For each word of `pat`, by index: the names holding one of its typo pieces
/// (`Pattern::typo_pieces`), found by the name scan. `None` for a word
/// with no pieces, or whose pieces the scan refuses: every name is tested for it then.
pub(crate) fn typo_candidates(
    view: &View<'_>,
    pat: &crate::fuzzy::Pattern,
    opt: &RowOptions,
) -> Vec<Option<IdSet>> {
    let mut out: Vec<Option<IdSet>> = vec![None; pat.len()];
    for (i, pieces) in pat.typo_pieces() {
        let found = pieces
            .iter()
            .map(|p| names_holding(view, p, pat.fold(), opt));
        out[i] = found
            .collect::<Result<Vec<_>, _>>()
            .ok()
            .map(|ids| ids.into_iter().flatten().collect());
    }
    out
}

/// See `Snapshot::close_folder_sets`.
pub(crate) fn close_folder_sets(
    view: &View<'_>,
    chains: &[Chain<'_>],
    fold: Fold,
    opt: &RowOptions,
) -> Result<(FolderSet, FolderSet), QueryError> {
    // The directory, read once for both sets, and the names its living folders carry.
    let dir = crate::within::Folders::read(view);
    let named = dir.name.iter().copied().filter(|&n| n < view.name_count());
    let folder_names: IdSet = named.collect();
    let mut near: Vec<ChainNames> = Vec::with_capacity(chains.len());
    let mut typo: Vec<ChainNames> = Vec::with_capacity(chains.len());
    let mut s = crate::fuzzy::Scratch::default();
    for chain in chains {
        let (mut n_words, mut t_words) = (Vec::new(), Vec::new());
        for (i, &word) in chain.words.iter().enumerate() {
            let mut n_names = chain_word_names(view, chain, i, word, fold, opt)?;
            let mut t_names = n_names.clone();
            if !chain.whole {
                let word = &*crate::fold::without_direction_controls(word);
                let pat = crate::fuzzy::Pattern::new(&[word], fold);
                if pat.any() {
                    let cands = typo_candidates(view, &pat, opt);
                    let cand = cands.first().and_then(Option::as_ref);
                    for id in folder_names.iter() {
                        let ok = |_: usize| cand.is_none_or(|names| names.contains(id));
                        if let Some(c) = pat.close(&view.name(id), &mut s, &ok) {
                            t_names.insert(id);
                            if c.typos == 0 {
                                n_names.insert(id);
                            }
                        }
                    }
                }
            }
            n_words.push(n_names);
            t_words.push(t_names);
        }
        near.push(ChainNames {
            words: n_words,
            whole: chain.whole,
        });
        typo.push(ChainNames {
            words: t_words,
            whole: chain.whole,
        });
    }
    Ok((
        crate::within::build_in(&dir, &near),
        crate::within::build_in(&dir, &typo),
    ))
}
