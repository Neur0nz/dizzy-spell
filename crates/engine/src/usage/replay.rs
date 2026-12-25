//! Replay the history against the ranking: how many keystrokes each past open would have
//! taken. The check that tells whether a change to the ranking helps this person, and the
//! data that fitting weights will need (design doc, "Measuring accuracy").
//!
//! Each use is replayed in time order with the history as it stood just before it. The text
//! typed for it is entered a character at a time; the use costs the characters typed until it
//! is the first top hit, or, when it never is, all of them plus the arrow presses down to it
//! (at most 8, and 10 more when it is not among the first 9). Top hits here are drawn from the
//! items used before whose names hold the words, which is what the window shows above its
//! list, and those picked before for the text typed so far whose names hold the words only as
//! letters in order (similar names, as `Engine::top_hits` takes them); files never used before
//! are not top hits and are counted apart. Freshness needs the index as it was then, which the
//! history does not keep, so it is left out.
//!
//! A use whose typed words are not all substrings of the name was picked from the similar
//! section (a similar pick): their share is how often a person abbreviates, which the
//! simulation behind similar top hits could only assume.

use super::log::Kind;
use super::{key_of_text, name_matches, name_start, weight, Features, Model, WEIGHTS};
use crate::Engine;
use index_core::fuzzy::{Pattern, Scratch};
use index_core::{fold_name, Fold};

/// What a replay found. Means are over the uses that count for each.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Replay {
    /// Uses replayed (opens, reveals, copies and jumps; imported history only feeds the past).
    pub uses: usize,
    /// Uses of an item never used before: no ranking can know them.
    pub new_items: usize,
    /// Uses with typed text, of items used before.
    pub typed: usize,
    /// Uses with typed text, of any item, and of those the similar picks: the typed words
    /// are not all substrings of the name.
    pub with_text: usize,
    pub similar_picks: usize,
    /// Of `typed`, the similar picks, and their mean keystrokes ranked by usage.
    pub similar_typed: usize,
    pub keys_similar: f64,
    /// Mean keystrokes for those, ranked by usage, and by the last use alone.
    pub keys: f64,
    pub keys_recent: f64,
    /// Mean reciprocal rank of the item for its whole text.
    pub mrr: f64,
    /// Of the uses of items used before, the share in the first five suggestions before any
    /// typing, by usage and by the last use alone.
    pub empty_top5: f64,
    pub empty_top5_recent: f64,
}

/// A ranking under test: the score of an item for the text typed so far and its first word.
type Scorer<'a> = dyn Fn(&Model, u32, &str, &[u8]) -> f64 + 'a;

/// Where `target` ranks among `cands` by `score`, ties broken by item order; `None` if absent.
fn rank_of(cands: &[(u32, f64)], target: u32) -> Option<usize> {
    let &(_, ts) = cands.iter().find(|c| c.0 == target)?;
    Some(
        cands
            .iter()
            .filter(|&&(id, s)| s > ts || (s == ts && id < target))
            .count()
            + 1,
    )
}

fn cost(rank: Option<usize>, typed: usize) -> f64 {
    match rank {
        Some(r) if r <= 9 => (typed + r - 1) as f64,
        _ => (typed + 8 + 10) as f64,
    }
}

/// Keystrokes to reach `target` for `text` under `score`, and its rank for the whole text.
fn keystrokes(m: &Model, text: &str, target: u32, score: &Scorer<'_>) -> (f64, Option<usize>) {
    let mut last = None;
    for (i, c) in text.char_indices() {
        if c == ' ' {
            continue;
        }
        let prefix = &text[..i + c.len_utf8()];
        let words: Vec<Vec<u8>> = prefix.split(' ').map(|w| w.as_bytes().to_vec()).collect();
        let first = words[0].clone();
        let refs: Vec<&[u8]> = words.iter().map(Vec::as_slice).collect();
        let pattern = Pattern::new(&refs, Fold::Bare);
        let picked = m.typed_boost(prefix);
        let mut scratch = Scratch::default();
        let cands: Vec<(u32, f64)> = m
            .items
            .iter()
            .enumerate()
            .filter(|(_, it)| it.used() && !it.lowered)
            .filter_map(|(id, it)| {
                let id = id as u32;
                if name_matches(it.name(), &words, &[], Fold::Bare) {
                    Some((id, score(m, id, prefix, &first)))
                } else if picked.contains_key(&id) && pattern.is_similar(it.name(), &mut scratch) {
                    // A similar name: how it matches the first word does not count.
                    Some((id, score(m, id, prefix, &[])))
                } else {
                    None
                }
            })
            .collect();
        last = rank_of(&cands, target);
        if last == Some(1) {
            return (prefix.chars().count() as f64, last);
        }
    }
    (cost(last, text.chars().count()), last)
}

/// Rank of `target` before any typing, under `score`.
fn empty_rank(m: &Model, target: u32, score: &Scorer<'_>) -> Option<usize> {
    let cands: Vec<(u32, f64)> = m
        .items
        .iter()
        .enumerate()
        .filter(|(_, it)| (it.used() || it.home) && !it.lowered)
        .map(|(id, _)| (id as u32, score(m, id as u32, "", &[])))
        .collect();
    rank_of(&cands, target)
}

/// Replay `events` (sorted by time) at the weights in use.
pub(crate) fn replay(events: &[super::log::Event]) -> Replay {
    let mut m = Model::new();
    let mut r = Replay::default();
    let (mut keys, mut keys_recent, mut mrr, mut top5, mut top5_recent, mut seen) =
        (0.0, 0.0, 0.0, 0usize, 0usize, 0usize);
    let mut keys_similar = 0.0;
    for e in events {
        let real = weight(e.kind) > 0.0 && !matches!(e.kind, Kind::Seed(_));
        if real {
            r.uses += 1;
            let now = e.at;
            let text = key_of_text(&e.text);
            let similar_pick = !text.is_empty() && {
                let words: Vec<Vec<u8>> = text.split(' ').map(|w| w.as_bytes().to_vec()).collect();
                let name = &e.path[name_start(&e.path)..];
                !name_matches(name, &words, &[], Fold::Bare)
            };
            if !text.is_empty() {
                r.with_text += 1;
                r.similar_picks += similar_pick as usize;
            }
            let target = m.id_of(&e.path).filter(|&id| m.items[id as usize].used());
            match target {
                None => r.new_items += 1,
                Some(target) => {
                    let follows = m.follows(now);
                    let ranked = |m: &Model, id: u32, key: &str, first: &[u8]| -> f64 {
                        let it = &m.items[id as usize];
                        let mut f: Features =
                            m.features(it, now as f64, &fold_name(first, Fold::Bare), Fold::Bare);
                        f.typed = m.typed_boost(key).get(&id).map_or(0.0, |b| b.0);
                        f.follows = follows.get(&id).copied().unwrap_or(0.0);
                        f.score(&WEIGHTS)
                    };
                    let recent = |m: &Model, id: u32, _: &str, _: &[u8]| -> f64 {
                        m.items[id as usize].last as f64
                    };
                    seen += 1;
                    let pinned = |r: Option<usize>| r.filter(|&r| r <= 5).is_some();
                    top5 += pinned(empty_rank(&m, target, &ranked)) as usize;
                    top5_recent += pinned(empty_rank(&m, target, &recent)) as usize;
                    if !text.is_empty() {
                        r.typed += 1;
                        let (k, rank) = keystrokes(&m, &text, target, &ranked);
                        keys += k;
                        if similar_pick {
                            r.similar_typed += 1;
                            keys_similar += k;
                        }
                        mrr += rank.map_or(0.0, |r| 1.0 / r as f64);
                        keys_recent += keystrokes(&m, &text, target, &recent).0;
                    }
                }
            }
        }
        m.apply(e);
    }
    if r.typed > 0 {
        r.keys = keys / r.typed as f64;
        r.keys_recent = keys_recent / r.typed as f64;
        r.mrr = mrr / r.typed as f64;
    }
    if r.similar_typed > 0 {
        r.keys_similar = keys_similar / r.similar_typed as f64;
    }
    if seen > 0 {
        r.empty_top5 = top5 as f64 / seen as f64;
        r.empty_top5_recent = top5_recent as f64 / seen as f64;
    }
    r
}

impl Engine {
    /// Replay the whole history against the ranking (see the module's notes).
    pub fn replay_history(&self) -> Replay {
        let mut g = self.usage();
        g.history.refresh();
        // Imports can add events older than those before them.
        let mut events = g.history.events().to_vec();
        events.sort_by_key(|e| e.at);
        drop(g);
        replay(&events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::log::Event;

    fn ev(at: i64, path: &str, text: &str) -> Event {
        Event {
            at,
            kind: Kind::Open,
            path: path.as_bytes().to_vec(),
            text: text.into(),
        }
    }

    #[test]
    fn a_habit_is_learned() {
        // The same file picked for the same text every day, among others.
        let mut events = Vec::new();
        for day in 0..20 {
            let t = 1_800_000_000 + day * 86_400;
            events.push(ev(t, "/r/report-2024.txt", "rep"));
            events.push(ev(t + 60, "/r/repo-notes.txt", ""));
            events.push(ev(t + 120, "/r/reply.txt", ""));
        }
        let r = replay(&events);
        assert_eq!(r.uses, 60);
        assert_eq!(r.new_items, 3);
        assert_eq!(r.typed, 19);
        // Found from the first letter, or before typing at all.
        assert!(r.keys <= 1.5, "{r:?}");
        assert!(r.mrr > 0.9, "{r:?}");
        assert!(r.empty_top5 > 0.9, "{r:?}");
    }

    #[test]
    fn similar_picks_are_counted_and_become_top_hits_once_picked() {
        // An abbreviation picked from the similar section every day, while a busier file
        // holds its first letters.
        let mut events = Vec::new();
        for day in 0..20 {
            let t = 1_800_000_000 + day * 86_400;
            events.push(ev(t, "/r/report.txt", "rprt"));
            for k in 1..4 {
                events.push(ev(t + 60 * k, "/r/rpr-tool.txt", ""));
            }
            events.push(ev(t + 600, "/r/notes.txt", "notes"));
        }
        let r = replay(&events);
        assert_eq!((r.with_text, r.similar_picks), (40, 20), "{r:?}");
        assert_eq!(r.similar_typed, 19, "{r:?}");
        // Once picked, it is the first top hit by the whole abbreviation at the latest.
        assert!(r.keys_similar <= 4.0, "{r:?}");
    }
}
