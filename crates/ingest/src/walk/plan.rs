//! What a walk starts from: the roots, and the folders above them that name them.

use super::pool::Job;
use super::walked::{Folder, Rec, NONE};
use super::{Local, WalkOptions};
use crate::failed::FailureKind;
use crate::list::{meta_of, Rules};
use crate::path::components;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The folders above each root, and the roots themselves: their entries, their folders
/// (numbered from 1; 0 is the base's root), and the jobs that list the roots.
pub(super) struct Plan {
    pub(super) chain: Local,
    pub(super) folders: Vec<Folder>,
    pub(super) jobs: Vec<Job>,
    pub(super) unreachable: Vec<PathBuf>,
}

pub(super) fn plan(roots: &[PathBuf], rules: &Rules, opt: &WalkOptions) -> Plan {
    let mut chain = Local::new(rules.wanted);
    let mut folders_head: Vec<Folder> = vec![Folder {
        entry: NONE,
        modified: 0,
        children: None,
        kept: None,
        unreadable: false,
        same: false,
    }];
    let mut by_path: HashMap<PathBuf, u32> = HashMap::new();
    let mut jobs = Vec::new();
    let mut unreachable = Vec::new();
    for root in roots {
        if rules.skipped(None, root) {
            continue;
        }
        // A root that cannot be reached is left as the index has it. Only one that is gone
        // ends its chain below, which removes its entry. One that did not resolve is not
        // looked at: its name may be a link's, which would be recorded in its place.
        // A place that was gone (`Rules::gone`) is looked at: still gone, it is removed.
        if rules.unresolved.contains(root) && !rules.gone.contains(root) {
            rules.learnt.failures.record(
                root,
                FailureKind::Unreachable,
                &"it could not be reached",
                false,
            );
            unreachable.push(root.clone());
            continue;
        }
        if let Err(e) = crate::net::root_metadata(root) {
            if !crate::net::gone(root, &e, rules.net.is_remote(root)) {
                // Tried again later: this may be a folder inside a root (one that failed
                // before, one that is new), which no one else looks at again.
                rules
                    .learnt
                    .failures
                    .record(root, FailureKind::Unreachable, &e, true);
                unreachable.push(root.clone());
                continue;
            }
        }
        if components(root).is_empty() {
            // `/`: the root is the base's root.
            jobs.push(Job {
                folder: 0,
                path: root.clone(),
                modified: None,
                base: NONE,
                at: opt.tables.at(root),
            });
            continue;
        }
        let mut ancestors: Vec<&Path> = root.ancestors().collect();
        ancestors.reverse();
        let mut parent = 0u32;
        for a in ancestors {
            let comps = components(a);
            let Some(name) = comps.last() else {
                continue;
            };
            if let Some(&f) = by_path.get(a) {
                parent = f;
                continue;
            }
            let m = match crate::net::root_metadata(a) {
                Ok(m) => m,
                // A folder that is gone ends the chain; the watcher removes its entry. One
                // whose share went away since the look above does not.
                Err(e) => {
                    if !crate::net::gone(a, &e, rules.net.is_remote(a)) {
                        rules
                            .learnt
                            .failures
                            .record(root, FailureKind::Unreachable, &e, true);
                        unreachable.push(root.clone());
                    }
                    break;
                }
            };
            let meta = meta_of(&m, name, rules.wanted);
            let (is_dir, modified) = (meta.is_dir, meta.modified);
            let at = chain.names.len();
            chain.names.extend_from_slice(name);
            chain.recs.push(Rec {
                folder: parent,
                name_at: at,
                name_len: name.len() as u32,
                is_dir,
                size: meta.size,
                modified,
            });
            chain.extras.push(&meta.extra);
            if !is_dir {
                break;
            }
            let f = folders_head.len() as u32;
            folders_head.push(Folder {
                entry: chain.recs.len() as u32 - 1,
                modified,
                children: None,
                kept: None,
                unreadable: false,
                same: false,
            });
            by_path.insert(a.to_path_buf(), f);
            parent = f;
            if a == root.as_path() {
                jobs.push(Job {
                    folder: f,
                    path: root.clone(),
                    modified: None,
                    base: NONE,
                    at: opt.tables.at(root),
                });
            }
        }
    }

    Plan {
        chain,
        folders: folders_head,
        jobs,
        unreachable,
    }
}
