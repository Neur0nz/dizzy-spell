//! `perf search-cost <source> <entries>`: what the passes behind fuzzy path search and
//! Everything-style patterns cost.
//!
//! Every pass runs over the base dictionary's distinct names, in lanes that take 4,096-name
//! pieces in turn, as `Snapshot::similar_names` does, so the numbers compare with it:
//!
//! - `subseq_all`: the app's similar pass (`Snapshot::similar_names`), the calibration.
//! - `folder_list`: the distinct names that living folders carry, from the folder directory.
//! - `subseq_folders`: the similar test over those folder names only (a fuzzy folder word).
//! - `typo_brute.k`: approximate substring with at most k edits (bit-parallel Myers) on
//!   every name, folded as queries are.
//! - `typo_pigeon.k`: the word cut into k+1 pieces, the names holding any piece found by the
//!   index's own scan (`names_holding`), then Myers on those only.
//! - `regex_lit`: the names holding a regex's required literal, by the scan, then the regex.
//! - `regex_all`: the regex on every folded name (a pattern with no usable literal).
//! - `path_dfa`: a lazy DFA's state carried down the folder tree (`path:` patterns): one pass
//!   over the folders, parents first.

use super::{median, out};
use index_core::{fold_byte, fold_into, Fold, Snapshot};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

const PIECE: u32 = 1 << 12;
const ROUNDS: usize = 5;

/// Run `f` over names `0..n` in lanes; each lane's results summed.
fn lanes(n: u32, f: &(dyn Fn(u32, u32) -> u64 + Sync)) -> u64 {
    let next = AtomicU32::new(0);
    let lanes = std::thread::available_parallelism().map_or(4, |x| x.get());
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..lanes)
            .map(|_| {
                s.spawn(|| {
                    let mut sum = 0;
                    loop {
                        let at = next.fetch_add(PIECE, Ordering::Relaxed);
                        if at >= n {
                            break;
                        }
                        sum += f(at, (at + PIECE).min(n));
                    }
                    sum
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).sum()
    })
}

/// Median wall time of `ROUNDS` runs of `f`, and its last result.
fn timed(label: &str, mut f: impl FnMut() -> u64) -> u64 {
    let mut times = Vec::new();
    let mut r = 0;
    for _ in 0..ROUNDS {
        let t = Instant::now();
        r = f();
        times.push(t.elapsed().as_secs_f64() * 1e3);
    }
    out(&format!("{label}.ms"), median(times), "ms");
    out(&format!("{label}.found"), r as f64, "names");
    r
}

/// A word prepared for bit-parallel approximate substring search (Myers 1999, Sellers'
/// semi-global form): at most 64 folded characters.
struct Myers {
    ascii: [u64; 128],
    other: Vec<(char, u64)>,
    m: u32,
}

impl Myers {
    fn new(word: &str) -> Myers {
        let mut me = Myers {
            ascii: [0; 128],
            other: Vec::new(),
            m: 0,
        };
        for (i, c) in word.chars().enumerate().take(64) {
            let bit = 1u64 << i;
            if (c as u32) < 128 {
                me.ascii[c as usize] |= bit;
            } else if let Some(e) = me.other.iter_mut().find(|e| e.0 == c) {
                e.1 |= bit;
            } else {
                me.other.push((c, bit));
            }
            me.m = i as u32 + 1;
        }
        me
    }

    #[inline]
    fn eq(&self, c: u32) -> u64 {
        if c < 128 {
            self.ascii[c as usize]
        } else {
            self.other
                .iter()
                .find(|e| e.0 as u32 == c)
                .map_or(0, |e| e.1)
        }
    }

    /// Whether some substring of `text` (folded characters) is within `k` edits of the word.
    #[inline]
    fn within(&self, text: impl Iterator<Item = u32>, k: u32) -> bool {
        let m = self.m;
        let mask = if m == 64 { !0 } else { (1u64 << m) - 1 };
        let hb = 1u64 << (m - 1);
        let (mut pv, mut mv, mut score) = (mask, 0u64, m);
        for c in text {
            let eq = self.eq(c);
            let xv = eq | mv;
            let xh = (((eq & pv).wrapping_add(pv)) ^ pv) | eq;
            let mut ph = mv | !(xh | pv);
            let mut mh = pv & xh;
            if ph & hb != 0 {
                score += 1;
            } else if mh & hb != 0 {
                score -= 1;
            }
            ph <<= 1;
            mh <<= 1;
            pv = (mh | !(xv | ph)) & mask;
            mv = ph & xv & mask;
            if score <= k {
                return true;
            }
        }
        false
    }

    /// `within` on a name, folded as a query folds it.
    fn name_within(&self, name: &[u8], k: u32, buf: &mut Vec<u8>) -> bool {
        if name.is_ascii() {
            return self.within(name.iter().map(|&b| fold_byte(b) as u32), k);
        }
        buf.clear();
        fold_into(name, Fold::Bare, buf);
        let s = String::from_utf8_lossy(buf);
        self.within(s.chars().map(|c| c as u32), k)
    }
}

/// The word cut into `k + 1` pieces of near-equal length.
fn pieces(word: &str, k: usize) -> Vec<String> {
    let cs: Vec<char> = word.chars().collect();
    let n = k + 1;
    (0..n)
        .map(|i| {
            cs[i * cs.len() / n..(i + 1) * cs.len() / n]
                .iter()
                .collect()
        })
        .collect()
}

pub fn run(snap: &Snapshot, subseq: &[String], typos: &[String], regexes: &[String]) {
    // The base dictionary's names (IDs past them are delta names; a fresh build has none).
    let dict_names = snap.base().names().dictionary().names() as u32;
    out("cost.distinct_names", dict_names as f64, "names");
    out("cost.folders", snap.folders() as f64, "folders");

    // Calibration: the app's similar pass.
    for w in subseq {
        let pat = index_core::fuzzy::Pattern::new(&[w.as_bytes()], Fold::Bare);
        timed(&format!("subseq_all[{w}]"), || {
            snap.similar_names(&pat, None, false).len() as u64
        });
    }

    // The same pass with the matcher alone (typos ruled out cheaply for these short words).
    for w in subseq {
        let pat = index_core::fuzzy::Pattern::new(&[w.as_bytes()], Fold::Bare);
        timed(&format!("matcher_close[{w}]"), || {
            lanes(dict_names, &|a, b| {
                let mut s = index_core::fuzzy::Scratch::default();
                let mut n = 0;
                snap.probe_for_names(a, b, |_, name| {
                    n += pat.close(name, &mut s, &|_| true).is_some_and(|c| !c.exact) as u64;
                });
                n
            })
        });
    }

    // Folder sets: the exact one, and the two loose ones of close matches.
    for chain in [&["lbi"][..], &["usr"][..], &["uesr", "lib"][..]] {
        let words: Vec<&[u8]> = chain.iter().map(|w| w.as_bytes()).collect();
        let refs = [index_core::Chain {
            words: &words,
            whole: false,
            also: &[],
        }];
        let label = chain.join("/");
        timed(&format!("folder_set_exact[{label}]"), || {
            snap.folder_set_of(&refs, Fold::Bare, &Default::default())
                .unwrap()
                .len()
        });
        timed(&format!("folder_sets_close[{label}]"), || {
            let (a, b) = snap
                .close_folder_sets(&refs, Fold::Bare, &Default::default())
                .unwrap();
            a.len() + b.len()
        });
    }

    // The names folders carry.
    let (parent, fname) = snap.folder_parents_and_names();
    let mut folder_names: Vec<u32> = Vec::new();
    timed("folder_list", || {
        let mut seen = vec![0u64; (dict_names as usize).div_ceil(64)];
        let mut list = Vec::new();
        for &n in &fname {
            if n == u32::MAX || n >= dict_names {
                continue;
            }
            let (w, b) = (n as usize / 64, 1u64 << (n % 64));
            if seen[w] & b == 0 {
                seen[w] |= b;
                list.push(n);
            }
        }
        list.sort_unstable();
        let len = list.len() as u64;
        folder_names = list;
        len
    });
    out(
        "folder_list.bytes",
        (folder_names.len() * 4) as f64 / 1e6,
        "MB",
    );
    for w in subseq {
        let pat = index_core::fuzzy::Pattern::new(&[w.as_bytes()], Fold::Bare);
        let fl = &folder_names;
        timed(&format!("subseq_folders[{w}]"), || {
            lanes(fl.len() as u32, &|a, b| {
                let mut s = index_core::fuzzy::Scratch::default();
                fl[a as usize..b as usize]
                    .iter()
                    .filter(|&&id| pat.is_similar(&snap.name_of(id), &mut s))
                    .count() as u64
            })
        });
    }

    // Typos.
    for w in typos {
        let len = w.chars().count();
        let k = if len >= 9 { 2 } else { 1 };
        let my = Myers::new(w);
        timed(&format!("typo_brute[{w}].k{k}"), || {
            lanes(dict_names, &|a, b| {
                let mut n = 0;
                let mut buf = Vec::new();
                snap.probe_for_names(a, b, |_, name| {
                    n += my.name_within(name, k as u32, &mut buf) as u64;
                });
                n
            })
        });
        let ps = pieces(w, k);
        let mut cands = 0usize;
        timed(&format!("typo_pigeon[{w}].k{k}"), || {
            let mut ids: Vec<u32> = Vec::new();
            for p in &ps {
                ids.extend(snap.names_holding(p.as_bytes(), Fold::Bare).unwrap());
            }
            ids.sort_unstable();
            ids.dedup();
            cands = ids.len();
            lanes(ids.len() as u32, &|a, b| {
                let mut buf = Vec::new();
                ids[a as usize..b as usize]
                    .iter()
                    .filter(|&&id| my.name_within(&snap.name_of(id), k as u32, &mut buf))
                    .count() as u64
            })
        });
        out(
            &format!("typo_pigeon[{w}].candidates"),
            cands as f64,
            "names",
        );
    }

    // Patterns. Each is `literal::regex`: the literal (may be empty) is what the scan finds.
    for spec in regexes {
        let (lit, re) = spec.split_once("::").unwrap_or(("", spec));
        let r = regex_automata::meta::Regex::new(&format!("(?i){re}")).expect("a regex");
        let label = format!("regex[{re}]");
        timed(&format!("{label}.all"), || {
            lanes(dict_names, &|a, b| {
                let mut n = 0;
                let mut buf = Vec::new();
                snap.probe_for_names(a, b, |_, name| {
                    let hay: &[u8] = if name.is_ascii() {
                        name
                    } else {
                        buf.clear();
                        fold_into(name, Fold::Bare, &mut buf);
                        &buf
                    };
                    n += r.is_match(hay) as u64;
                });
                n
            })
        });
        if !lit.is_empty() {
            let mut cands = 0usize;
            timed(&format!("{label}.lit"), || {
                let ids = snap.names_holding(lit.as_bytes(), Fold::Bare).unwrap();
                cands = ids.len();
                lanes(ids.len() as u32, &|a, b| {
                    let mut buf = Vec::new();
                    ids[a as usize..b as usize]
                        .iter()
                        .filter(|&&id| {
                            let name = snap.name_of(id);
                            buf.clear();
                            fold_into(&name, Fold::Bare, &mut buf);
                            r.is_match(&buf[..])
                        })
                        .count() as u64
                })
            });
            out(&format!("{label}.lit_candidates"), cands as f64, "names");
        }
    }

    // `path:` patterns: a lazy DFA's state per folder, from its parent's over `/` + its name.
    for spec in regexes {
        let re = spec.split_once("::").map_or(spec.as_str(), |x| x.1);
        let dfa = regex_automata::hybrid::dfa::DFA::new(&format!("(?i){re}")).expect("a regex");
        let mut moved = 0u64;
        let mut distinct = 0usize;
        timed(&format!("path_dfa[{re}]"), || {
            let mut cache = dfa.create_cache();
            let start = dfa
                .start_state_forward(&mut cache, &regex_automata::Input::new(""))
                .expect("a start state");
            const UNSET: u32 = u32::MAX;
            // States by folder ID, as indexes into `states`.
            let mut state = vec![UNSET; parent.len()];
            let mut states = vec![start];
            let mut index: std::collections::HashMap<regex_automata::hybrid::LazyStateID, u32> =
                std::collections::HashMap::from([(start, 0)]);
            let mut stack = Vec::new();
            let mut buf = Vec::new();
            let mut matched = 0u64;
            let mut memo: std::collections::HashMap<(u32, u32), u32> =
                std::collections::HashMap::new();
            for id in 0..parent.len() {
                if fname[id] == u32::MAX || state[id] != UNSET {
                    continue;
                }
                // Up to the first folder whose state is known, then down again.
                let mut f = id;
                while f != usize::MAX && fname[f] != u32::MAX && state[f] == UNSET {
                    stack.push(f);
                    let p = parent[f];
                    f = if p == u32::MAX || p as usize == f {
                        usize::MAX
                    } else {
                        p as usize
                    };
                }
                let mut sid = if f == usize::MAX || fname[f] == u32::MAX {
                    start
                } else {
                    states[state[f] as usize]
                };
                while let Some(g) = stack.pop() {
                    // Folder names repeat: (state, name) to state is remembered.
                    let key = (index[&sid], fname[g]);
                    if let Some(&to) = memo.get(&key) {
                        sid = states[to as usize];
                    } else {
                        let name = snap.name_of(fname[g]);
                        buf.clear();
                        buf.push(b'/');
                        fold_into(&name, Fold::Bare, &mut buf);
                        for &b in &buf {
                            sid = dfa.next_state(&mut cache, sid, b).expect("cache");
                        }
                        let to = *index.entry(sid).or_insert_with(|| {
                            states.push(sid);
                            states.len() as u32 - 1
                        });
                        memo.insert(key, to);
                    }
                    if sid.is_match() {
                        matched += 1;
                    }
                    let at = *index.entry(sid).or_insert_with(|| {
                        states.push(sid);
                        states.len() as u32 - 1
                    });
                    state[g] = at;
                }
            }
            moved = state
                .iter()
                .filter(|&&s| {
                    s != UNSET && states[s as usize] != start && !states[s as usize].is_dead()
                })
                .count() as u64;
            distinct = states.len();
            matched
        });
        out(
            &format!("path_dfa[{re}].folders_live_off_start"),
            moved as f64,
            "folders",
        );
        out(
            &format!("path_dfa[{re}].distinct_states"),
            distinct as f64,
            "states",
        );
        out(
            &format!("path_dfa[{re}].state_bytes"),
            (parent.len() * 4) as f64 / 1e6,
            "MB",
        );
    }
}
