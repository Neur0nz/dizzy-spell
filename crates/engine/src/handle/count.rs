//! Counts of a query's matches, in all and by type.

use crate::handle::{Pinned, Scope, Tab};
use crate::{FileType, Handle, KindFilter};
use index_core::{RowOptions, TinyCount};

/// A count as far as it is known (`Handle::quick_count`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    Exact(u64),
    /// At most this many: the exact count is still to come (`Handle::count`).
    AtMost(u64),
}

impl Handle {
    /// The number of matches with `tab` applied.
    pub(crate) fn total(&self, tab: Tab) -> u64 {
        self.run(0, 0, true, tab).and_then(|h| h.0).unwrap_or(0)
    }

    /// How many matches fall in each type tab, ignoring the query's own `type:`. Exact.
    /// Answered by the core in one pass when it can, else one count per tab; call it off the
    /// interface thread.
    pub fn type_counts(&self) -> TypeCounts {
        let _busy = self.activity.enter();
        if let Some(c) = &self.content {
            return c.type_counts();
        }
        // A refused query matches nothing, in every tab; the one-pass count below does not
        // see the refusal.
        if self.refused.is_some() {
            return TypeCounts::default();
        }
        // `type:app` is no tab: the tabs count its matches, and `apps` its groups.
        if let Some(m) = self
            .merged()
            .filter(|_| self.q.file_type != Some(FileType::Apps))
        {
            return self.with_apps(m.counts);
        }
        let c = self
            .type_counts_at_once()
            .unwrap_or_else(|| self.type_counts_by_tab());
        if self.cancelled() {
            return TypeCounts::default();
        }
        self.with_apps(c)
    }

    /// `c` with the count of a `type:app` query, which is not a tab: its own count.
    pub(crate) fn with_apps(&self, mut c: TypeCounts) -> TypeCounts {
        if self.q.file_type == Some(FileType::Apps) {
            c.apps = self.count();
        }
        c
    }

    /// `type_counts` by its definition: one count per tab.
    pub(crate) fn type_counts_by_tab(&self) -> TypeCounts {
        let mut c = TypeCounts {
            all: self.total(Tab::Ignore),
            ..TypeCounts::default()
        };
        if c.all == 0 {
            return c;
        }
        let mut rest = c.all;
        for t in [
            FileType::Folders,
            FileType::Code,
            FileType::Documents,
            FileType::Images,
        ] {
            let n = self.total(Tab::Only(t));
            *c.get_mut(t) = n;
            rest = rest.saturating_sub(n);
        }
        c.other = rest;
        c
    }

    /// `type_counts` from one core pass, when the core can answer the query so: no folder
    /// scope, no `file:` or `folder:`. With a size, date or flag filter the pass is one walk
    /// of the rows, else one over the matching names.
    fn type_counts_at_once(&self) -> Option<TypeCounts> {
        let pinned = self.snap.as_ref()?;
        if !matches!(self.scope(), Scope::All)
            || self.q.kind != KindFilter::Any
            || self.q.names_folders()
        {
            return None;
        }
        const FILES: [FileType; 3] = [FileType::Code, FileType::Documents, FileType::Images];
        let sets = FILES.map(|t| t.exts().expect("a tab of files has extensions"));
        let t = self.with_core_query(None, None, |rq| {
            rq.want_total = true;
            match pinned {
                Pinned::Snap(snap) => snap.query_tabs(rq, &sets, &RowOptions::default()),
                Pinned::Tiny(view) => {
                    // With changes the tabs are counted one by one.
                    if sets.iter().any(|s| s.outside) || !view.unchanged() {
                        return Ok(None);
                    }
                    view.tiny().query_tabs(rq, &sets.map(|s| s.exts))
                }
            }
        });
        let t = t.ok()??;
        let mut c = TypeCounts {
            all: t.all,
            folders: t.folders,
            ..TypeCounts::default()
        };
        let mut rest = c.all.saturating_sub(c.folders);
        for (ty, n) in FILES.into_iter().zip(t.files) {
            *c.get_mut(ty) = n;
            rest = rest.saturating_sub(n);
        }
        c.other = rest;
        Some(c)
    }

    /// Whether `quick_count` tells something well before `count` does, and at little cost: the
    /// tiny profile's upper bound. From the full index it is a count of its own, and of a
    /// search inside files the rows and `content_progress` tell as much.
    pub fn bounds_count(&self) -> bool {
        self.content.is_none() && matches!(self.snap, Some(Pinned::Tiny(_)))
    }

    /// The count as far as it is known at once: exact from the full index, and from the tiny
    /// profile's when its directory tells it; otherwise an upper bound, to show ("at most N")
    /// until `count` gives the exact number. Cheap with the tiny profile (a read or two).
    pub fn quick_count(&self) -> Count {
        if self.merge && self.content.is_none() {
            match self.memo.merged.get() {
                Some(Some(m)) => return Count::Exact(m.len() as u64),
                // Too many to merge: every match is a row.
                Some(None) => {}
                // The groups are at most the matches.
                None => {
                    return match self.raw_quick_count() {
                        Count::Exact(n) | Count::AtMost(n) => Count::AtMost(n),
                    }
                }
            }
        }
        self.raw_quick_count()
    }

    /// `quick_count` of the matches, copies each counted.
    fn raw_quick_count(&self) -> Count {
        let _busy = self.activity.enter();
        if let Some(&n) = self.memo.count.get() {
            return Count::Exact(n);
        }
        if let Some(c) = &self.content {
            let p = c.progress();
            return match p {
                // As `count`: a stopped scan counts nothing.
                _ if c.stopped() => Count::Exact(0),
                _ if p.done => Count::Exact(p.found),
                // The hits decided so far, in any order, and every candidate not decided yet.
                _ if p.listed => Count::AtMost(p.found + (p.candidates - p.read)),
                // At most every match of the name, less the folders and the files the source
                // cannot read, which are not known yet.
                _ => Count::AtMost(match c.names().quick_count() {
                    Count::Exact(n) | Count::AtMost(n) => n,
                }),
            };
        }
        match &self.snap {
            Some(Pinned::Tiny(t)) => {
                let scope = self.path_scope();
                let c = self.full_query(Tab::Own, |_, rq| t.quick_count(rq, scope.as_deref()).ok());
                match c.flatten() {
                    Some(TinyCount::Exact(n)) => Count::Exact(*self.memo.count.get_or_init(|| n)),
                    Some(TinyCount::AtMost(n)) => Count::AtMost(n),
                    // Refused, or nothing can match.
                    None => Count::Exact(*self.memo.count.get_or_init(|| 0)),
                }
            }
            _ => Count::Exact(self.raw_count()),
        }
    }

    /// The exact number of matches. Computed once per handle; call it off the interface
    /// thread. With the tiny profile a word of five letters or more tests every candidate
    /// name (tens to hundreds of milliseconds at 20M entries): show `quick_count` first.
    pub fn count(&self) -> u64 {
        if let Some(m) = self.merged() {
            return m.len() as u64;
        }
        self.raw_count()
    }

    /// The number of matches, copies each counted (`count` without merging).
    pub(crate) fn raw_count(&self) -> u64 {
        let _busy = self.activity.enter();
        if let Some(&n) = self.memo.count.get() {
            return n;
        }
        if let Some(c) = &self.content {
            let p = c.wait_done();
            if !p.done || c.stopped() {
                return 0;
            }
            return *self.memo.count.get_or_init(|| p.found);
        }
        let n = self.total(Tab::Own);
        if self.cancelled() {
            return 0;
        }
        *self.memo.count.get_or_init(|| n)
    }
}

/// Matches per type tab. `all` is the sum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TypeCounts {
    pub all: u64,
    pub folders: u64,
    pub code: u64,
    pub documents: u64,
    pub images: u64,
    pub other: u64,
    /// The matches of a `type:app` query, whose type is not a tab: zero for any other.
    pub apps: u64,
}

impl TypeCounts {
    pub(crate) fn get_mut(&mut self, t: FileType) -> &mut u64 {
        match t {
            FileType::Folders => &mut self.folders,
            FileType::Code => &mut self.code,
            FileType::Documents => &mut self.documents,
            FileType::Images => &mut self.images,
            FileType::Other => &mut self.other,
            FileType::Apps => &mut self.apps,
        }
    }

    /// The matches of a tab, or of `type:app` (`apps`).
    pub fn get(&self, t: FileType) -> u64 {
        let mut c = *self;
        *c.get_mut(t)
    }
}
