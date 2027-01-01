//! The parallel walker: lists every folder under the roots once, without admin rights.
//!
//! Workers share a stack of folders to list. Each worker keeps what it lists in its own vectors,
//! and the vectors are joined once at the end, so the only shared state while walking is the
//! stack and a counter of folder numbers. A folder gets its number when its parent lists it, so
//! a parent's number is always below its children's: numbering order is parent-first.

mod first;
mod options;
mod plan;
mod pool;
mod seen;
#[cfg(test)]
mod testing;
mod walked;

pub(crate) use first::{tiny_unasked, walk_first_normalised};
pub use first::{
    walk_staged, End, Ending, First, FirstOptions, SaveFirst, TinyOut, BUILD_BYTES_PER_ENTRY,
};
pub use options::WalkOptions;
pub(crate) use options::WATCHER_OUTAGE_WAIT;
pub(crate) use pool::{Hook, ToWatch};
pub(crate) use seen::{to_keep, Seen};
pub use seen::{Baseline, Compare};
pub use walked::Walked;
pub(crate) use walked::NONE;

use crate::list::{Child, Rules};
use crate::path::{components, roots as normalise_roots};
use index_core::AttrSet;
use plan::{plan, Plan};
use pool::{run, Job, Out, Rest, Walk};
use std::collections::HashSet;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use walked::{Extras, Folder, Rec};

/// What one worker found.
struct Local {
    names: Vec<u8>,
    recs: Vec<Rec>,
    extras: Extras,
    /// Folders this worker numbered: number, its entry's local position, modified.
    found: Vec<(u32, u32, i64)>,
    /// Folders this worker listed: number, local range of children, time to keep.
    listed: Vec<(u32, Range<u32>, Option<i64>)>,
    /// Folders this worker could not list.
    failed: Vec<u32>,
    /// Folders this worker listed as the baseline holds them.
    same: Vec<u32>,
    unreadable: u64,
    cut_short: u64,
}

impl Local {
    fn new(wanted: AttrSet) -> Local {
        Local {
            names: Vec::new(),
            recs: Vec::new(),
            extras: Extras::new(wanted),
            found: Vec::new(),
            listed: Vec::new(),
            failed: Vec::new(),
            same: Vec::new(),
            unreadable: 0,
            cut_short: 0,
        }
    }
}

/// The rules of a walk of all of `roots`, and the roots normalised.
fn whole_walk(roots: &[PathBuf], opt: &WalkOptions) -> io::Result<(Rules, Vec<PathBuf>)> {
    let (rules, roots) = Rules::for_roots(opt, normalise_roots(roots, opt.roots_are_places)?);
    // What failed before is found again.
    rules.learnt.failures.clear();
    Ok((rules, roots))
}

/// Walk the roots. A root inside another is walked once, as part of the outer one. Links are
/// recorded as entries and never followed.
pub fn walk(roots: &[PathBuf], opt: &WalkOptions) -> io::Result<Walked> {
    let (rules, roots) = whole_walk(roots, opt)?;
    Ok(walk_normalised(roots, &rules, opt, None, None))
}

pub(crate) fn walk_normalised(
    roots: Vec<PathBuf>,
    rules: &Rules,
    opt: &WalkOptions,
    hook: Option<Hook<'_>>,
    seen: Option<&Seen<'_>>,
) -> Walked {
    let (plan, gone) = begin(&roots, rules, opt, seen);
    walk_plan(plan, gone, roots, rules, opt, hook, seen, None)
}

/// As `walk_normalised`, in parts of about `part` each, handed to `emit` as they are done, each
/// with whether it is the last: what a long walk has found is then sent, and kept, whatever
/// becomes of the rest. Each part holds the folders it listed, and those on the way to them.
pub(crate) fn walk_parts(
    roots: Vec<PathBuf>,
    rules: &Rules,
    opt: &WalkOptions,
    hook: Option<Hook<'_>>,
    seen: Option<&Seen<'_>>,
    part: Duration,
    emit: &mut dyn FnMut(Arc<Walked>, bool),
) {
    let (mut now, mut gone) = begin(&roots, rules, opt, seen);
    loop {
        let rest = Rest {
            until: Instant::now() + part,
            left: Mutex::default(),
        };
        let gone = std::mem::take(&mut gone);
        let some = Some(&rest);
        let w = walk_plan(now, gone, roots.clone(), rules, opt, hook, seen, some);
        let w = Arc::new(w);
        let left = rest.left.into_inner().unwrap();
        let cancelled = opt.cancel.as_deref().is_some_and(|c| c.load(Relaxed));
        if left.is_empty() || cancelled {
            return emit(w, true);
        }
        now = plan::go_on(&w, left);
        emit(w, false);
    }
}

/// What a walk of `roots` starts from, and the roots that are gone.
fn begin(
    roots: &[PathBuf],
    rules: &Rules,
    opt: &WalkOptions,
    seen: Option<&Seen<'_>>,
) -> (Plan, Vec<PathBuf>) {
    let mut plan = plan(roots, rules, opt);
    let listed: HashSet<&Path> = plan.jobs.iter().map(|j| j.path.as_path()).collect();
    let gone: Vec<PathBuf> = roots
        .iter()
        .filter(|r| !listed.contains(r.as_path()) && !plan.unreachable.contains(r))
        .cloned()
        .collect();
    if let Some(b) = seen.and_then(|s| s.baseline) {
        for j in &mut plan.jobs {
            let comps = components(&j.path);
            let refs: Vec<&[u8]> = comps.iter().map(Vec::as_slice).collect();
            j.base = b.folder(&refs).unwrap_or(NONE);
        }
    }
    (plan, gone)
}

/// List what `plan` holds and all beneath it, or as much as `rest` leaves time for.
#[allow(clippy::too_many_arguments)]
fn walk_plan(
    plan: Plan,
    gone: Vec<PathBuf>,
    roots: Vec<PathBuf>,
    rules: &Rules,
    opt: &WalkOptions,
    hook: Option<Hook<'_>>,
    seen: Option<&Seen<'_>>,
    rest: Option<&Rest>,
) -> Walked {
    let Plan {
        chain,
        folders: folders_head,
        jobs,
        unreachable,
    } = plan;
    let next = AtomicU32::new(folders_head.len() as u32);
    let (locals, ()) = run(
        Walk {
            roots: &roots,
            rules,
            opt,
            hook,
            seen,
            next: &next,
            rest,
        },
        jobs,
        || Local::new(rules.wanted),
        || (),
    );

    // Join: the chain first, then each worker's entries.
    let total = next.load(Relaxed) as usize;
    let mut folders = folders_head;
    folders.resize(
        total,
        Folder {
            entry: NONE,
            modified: 0,
            children: None,
            kept: None,
            unreadable: false,
            same: false,
        },
    );
    let mut w = Walked {
        names: chain.names,
        recs: chain.recs,
        extras: chain.extras,
        folders: Vec::new(),
        roots,
        unreachable_roots: unreachable,
        gone_roots: gone,
        unreadable: 0,
        cut_short: 0,
        // Counted for each part apart.
        skipped: seen.map_or(0, |s| s.skipped.swap(0, Relaxed)),
        same: 0,
    };
    let mut same = Vec::new();
    for l in locals {
        let off = w.recs.len() as u32;
        let name_off = w.names.len();
        w.names.extend_from_slice(&l.names);
        w.recs.extend(l.recs.iter().map(|r| Rec {
            name_at: r.name_at + name_off,
            ..*r
        }));
        w.extras.append(&l.extras);
        for (f, entry, modified) in l.found {
            let slot = &mut folders[f as usize];
            slot.entry = off + entry;
            slot.modified = modified;
        }
        for (f, r, kept) in l.listed {
            let slot = &mut folders[f as usize];
            slot.children = Some(off + r.start..off + r.end);
            slot.kept = kept;
        }
        for f in l.failed {
            folders[f as usize].unreadable = true;
        }
        same.extend(l.same);
        w.unreadable += l.unreadable;
        w.cut_short += l.cut_short;
    }
    w.same = same.len() as u64;
    for f in same {
        folders[f as usize].same = true;
    }
    w.folders = folders;
    w
}

impl Out for Local {
    fn listed(
        &mut self,
        job: &Job,
        children: Vec<Child>,
        kept: Option<i64>,
        next: &AtomicU32,
        jobs: &mut Vec<Job>,
        bases: &[Option<u32>],
    ) {
        let start = self.recs.len() as u32;
        for (i, c) in children.into_iter().enumerate() {
            let base = bases.get(i).copied().flatten().unwrap_or(NONE);
            push(self, jobs, next, job, c, base);
        }
        self.listed
            .push((job.folder, start..self.recs.len() as u32, kept));
    }
    fn same(
        &mut self,
        job: &Job,
        children: Vec<Child>,
        _kept: Option<i64>,
        next: &AtomicU32,
        jobs: &mut Vec<Job>,
        bases: &[Option<u32>],
    ) {
        // Only the folders the walk goes into: their own entries, for their items.
        for (i, c) in children.into_iter().enumerate() {
            if c.descend {
                let base = bases.get(i).copied().flatten().unwrap_or(NONE);
                push(self, jobs, next, job, c, base);
            }
        }
        self.same.push(job.folder);
    }
    fn unreadable(&mut self, job: &Job, cut_short: bool) {
        self.failed.push(job.folder);
        self.unreadable += 1;
        self.cut_short += u64::from(cut_short);
    }
}

fn push(l: &mut Local, new_jobs: &mut Vec<Job>, next: &AtomicU32, job: &Job, c: Child, base: u32) {
    let name = c.name.as_encoded_bytes();
    let at = l.names.len();
    l.names.extend_from_slice(name);
    l.recs.push(Rec {
        folder: job.folder,
        name_at: at,
        name_len: name.len() as u32,
        is_dir: c.meta.is_dir,
        size: c.meta.size,
        modified: c.meta.modified,
    });
    l.extras.push(&c.meta.extra);
    if c.descend {
        let f = next.fetch_add(1, Relaxed);
        l.found.push((f, l.recs.len() as u32 - 1, c.meta.modified));
        new_jobs.push(Job {
            folder: f,
            path: job.path.join(&c.name),
            modified: Some(c.meta.modified),
            base,
            at: c.at,
        });
    }
}
