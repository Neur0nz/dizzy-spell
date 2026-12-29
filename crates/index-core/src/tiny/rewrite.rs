//! Writing the tiny file again from the file and the changes beside it (`TinyLive`), without
//! the index ever held whole.
//!
//! The source walks the index the two make: a folder the changes answer for (imported, or new)
//! gives the shadow's children; any other gives its group from the file. Names keep their
//! order: the file's names that still have entries, with the names only the changes have
//! slotted in among them, so a name's new ID is its old one less the dead names below it and
//! plus the new names placed below it. The file written is the one a fresh write of the same
//! index would give, byte for byte.

use super::build::{build, Row, Source};
use super::format::{get_varint, FOLDERS_PER_PAGE, LONG_PATH, PAGE};
use super::live::TinyView;
use super::{Tiny, TinyWritten};
use crate::attr::AttrSet;
use crate::fold::{cmp_folded, SEP};
use crate::pager::Frame;
use crate::snapshot::Snapshot;
use crate::tree::FolderId;
use crate::view::View;
use crate::ROOT;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// A folder of the index the file and the changes make.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Node {
    /// A folder of the file the changes did not touch: its children are its group there.
    File(u32),
    /// A folder whose children the shadow holds.
    Shadow(FolderId),
}

/// The file and the changes over it, frozen, as a source to write a tiny file from.
pub(crate) struct LiveSource<'a> {
    tiny: &'a Tiny,
    view: View<'a>,
    imported: &'a HashSet<FolderId>,
    copied: &'a HashMap<FolderId, u32>,
    /// Listed times of the file's folders set since it was written (`TinyLive::freeze`).
    listed: &'a BTreeMap<u32, Option<i64>>,
    snap: &'a Snapshot,
    /// Set to give up the write.
    stop: Option<&'a AtomicBool>,
    /// The file's names left with no entry, sorted.
    dead: Vec<u32>,
    /// For each name only the changes have, in order: how many of the file's names sort
    /// before it.
    before: Vec<u32>,
    /// Those names' bytes, in the same order.
    added: Vec<Vec<u8>>,
    /// The shadow's name IDs to the new file's.
    shadow_ids: HashMap<u32, u32>,
    /// Readers of the file's sections for the depth-first pass.
    read: RefCell<Readers>,
}

/// Pages a stretch read ahead takes.
const STRETCH: u64 = 64;
/// Folder pages kept decoded at most.
const FOLDER_PAGES: usize = 1024;

/// The file's sections as the depth-first pass reads them: rows and paths in the order the
/// pass meets them (forward, read ahead in stretches), folder records near where it is.
#[derive(Default)]
struct Readers {
    rows: Ahead,
    paths: Ahead,
    folder_pages: HashMap<u64, Arc<Frame>>,
    /// The path page being read: its number, the next folder in it, where its next entry is,
    /// the entries left, and the path just decoded.
    path_page: Option<(usize, u32, usize, u32)>,
    path: Vec<u8>,
}

/// A section read forward a stretch at a time.
#[derive(Default)]
struct Ahead {
    first: u64,
    buf: Vec<u8>,
}

impl Ahead {
    /// Page `p` of the section at `at`, which has `pages` pages.
    fn page(&mut self, tiny: &Tiny, at: u64, pages: u64, p: u64) -> &[u8] {
        let held = (self.buf.len() / PAGE) as u64;
        if p < self.first || p >= self.first + held {
            let n = STRETCH.min(pages.saturating_sub(p)).max(1);
            self.buf = tiny.sweep(at, p, n as usize);
            self.first = p;
        }
        let o = ((p - self.first) as usize) * PAGE;
        &self.buf[o..o + PAGE]
    }
}

impl<'a> LiveSource<'a> {
    pub(crate) fn new(
        view: &'a TinyView,
        imported: &'a HashSet<FolderId>,
        copied: &'a HashMap<FolderId, u32>,
        listed: &'a BTreeMap<u32, Option<i64>>,
    ) -> io::Result<LiveSource<'a>> {
        let tiny: &Tiny = &view.tiny;
        let snap: &Snapshot = &view.snap;
        let mut s = LiveSource {
            tiny,
            view: snap.view(),
            imported,
            copied,
            listed,
            snap,
            stop: None,
            dead: Vec::new(),
            before: Vec::new(),
            added: Vec::new(),
            shadow_ids: HashMap::new(),
            read: RefCell::new(Readers::default()),
        };
        // Entries per name the changes hold, and those the file's hidden rows held.
        let mut shadow_count: HashMap<u32, u64> = HashMap::new();
        let mut stack = vec![ROOT];
        let mut living = Vec::new();
        while let Some(f) = stack.pop() {
            if !s.answers(f) {
                continue;
            }
            s.view.living_rows_into(f, &mut living);
            for &(id, r) in &living {
                *shadow_count.entry(id).or_default() += 1;
                let (_, found) = s.view.row(r);
                if let Some(k) = found.folder {
                    stack.push(k);
                }
            }
        }
        let mut delta: HashMap<u32, i64> = HashMap::new();
        let mut added: Vec<(Vec<u8>, u32, u32)> = Vec::new();
        let mut kept: Vec<(u32, u32)> = Vec::new();
        for (&id, &n) in &shadow_count {
            let name = s.view.name(id).to_vec();
            match tiny.locate_name(&name) {
                (old, true) => {
                    *delta.entry(old).or_default() += n as i64;
                    kept.push((id, old));
                }
                (before, false) => added.push((name, before, id)),
            }
        }
        for &(lo, hi) in &view.hidden {
            tiny.each_row(lo, hi, false, None, |_, rec| {
                *delta.entry(rec.name).or_default() -= 1;
                ControlFlow::Continue(())
            });
        }
        for (&old, &d) in &delta {
            if d < 0 && tiny.name_weight(old) as i64 + d <= 0 {
                s.dead.push(old);
            }
        }
        s.dead.sort_unstable();
        added.sort_by(|a, b| cmp_folded(&a.0, &b.0));
        for (i, (name, before, id)) in added.into_iter().enumerate() {
            let new = before - s.dead_below(before) + i as u32;
            s.shadow_ids.insert(id, new);
            s.before.push(before);
            s.added.push(name);
        }
        for (id, old) in kept {
            let new = s.renumber(old);
            s.shadow_ids.insert(id, new);
        }
        Ok(s)
    }

    /// Whether the shadow answers for the children of its folder `f`.
    fn answers(&self, f: FolderId) -> bool {
        self.imported.contains(&f) || !self.copied.contains_key(&f)
    }

    fn node(&self, f: FolderId) -> Node {
        if self.answers(f) {
            Node::Shadow(f)
        } else {
            Node::File(self.copied[&f])
        }
    }

    /// The file's folder `f`: group start, parent, name, subtree size.
    fn folder(&self, f: u32) -> (u64, u32, u32, u32) {
        let t = self.tiny;
        let p = f as u64 / FOLDERS_PER_PAGE as u64;
        let mut r = self.read.borrow_mut();
        if !r.folder_pages.contains_key(&p) {
            if r.folder_pages.len() >= FOLDER_PAGES {
                r.folder_pages.clear();
            }
            r.folder_pages.insert(p, t.page(t.folders_at, p));
        }
        let (start, _, parent, name, size) = t.folder_in(&r.folder_pages[&p], f);
        (start, parent, name, size)
    }

    /// The rows of the file's folder `f`'s own children.
    fn group(&self, f: u32) -> (u64, u64) {
        let start = self.folder(f).0;
        let end = if f + 1 < self.tiny.folders {
            self.folder(f + 1).0
        } else {
            self.tiny.rows
        };
        (start, end.max(start))
    }

    /// The last name of the file's folder `f`'s path, into `out`.
    fn path_name(&self, f: u32, out: &mut Vec<u8>) -> io::Result<()> {
        let t = self.tiny;
        let bad = || io::Error::other("the file's folder paths do not add up");
        let mut held = self.read.borrow_mut();
        let r = &mut *held;
        let fences = &t.path_fences;
        let want = fences
            .partition_point(|&x| x <= f)
            .checked_sub(1)
            .ok_or_else(bad)?;
        let fresh = match r.path_page {
            Some((p, next, _, _)) => p != want || next > f,
            None => true,
        };
        if fresh {
            let b = r
                .paths
                .page(t, t.paths_at, fences.len() as u64, want as u64);
            let n = u16::from_le_bytes([b[0], b[1]]) as u32;
            r.path_page = Some((want, fences[want], 2, n));
            r.path.clear();
        }
        loop {
            let (p, next, at, left) = r.path_page.expect("set");
            if left == 0 {
                return Err(bad());
            }
            let b = r.paths.page(t, t.paths_at, fences.len() as u64, p as u64);
            let mut at = at;
            let (Some(shared), Some(len)) = (get_varint(b, &mut at), get_varint(b, &mut at)) else {
                return Err(bad());
            };
            let long = len == LONG_PATH;
            let (shared, len) = (shared as usize, if long { 0 } else { len as usize });
            if shared > r.path.len() || at + len > PAGE {
                return Err(bad());
            }
            r.path.truncate(shared);
            r.path.extend_from_slice(&b[at..at + len]);
            r.path_page = Some((p, next + 1, at + len, left - 1));
            if next == f && long {
                break;
            }
            if next == f {
                let last = r.path.iter().rposition(|&c| c == SEP).map_or(0, |i| i + 1);
                out.extend_from_slice(&r.path[last..]);
                return Ok(());
            }
        }
        drop(held);
        out.extend_from_slice(&t.name_bytes(self.folder(f).2));
        Ok(())
    }

    /// An error once the write is to stop.
    fn go_on(&self) -> io::Result<()> {
        match self.stop {
            Some(s) if s.load(std::sync::atomic::Ordering::Relaxed) => {
                Err(io::Error::other("the write was stopped"))
            }
            _ => Ok(()),
        }
    }

    fn dead_below(&self, old: u32) -> u32 {
        self.dead.partition_point(|&d| d < old) as u32
    }

    /// The new ID of the file's living name `old`.
    fn renumber(&self, old: u32) -> u32 {
        old - self.dead_below(old) + self.before.partition_point(|&b| b <= old) as u32
    }
}

impl Source for LiveSource<'_> {
    type Folder = Node;

    fn attrs(&self) -> AttrSet {
        self.tiny.attrs()
    }

    fn names(&self) -> usize {
        self.tiny.names as usize - self.dead.len() + self.added.len()
    }

    fn each_name(&self, f: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        let mut k = 0;
        let mut dead = self.dead.iter().peekable();
        for p in 0..self.tiny.name_fences.len() as u32 {
            if p % 64 == 0 {
                self.go_on()?;
            }
            let page = self.tiny.name_page(p);
            for n in &page.names {
                while k < self.added.len() && self.before[k] <= n.id {
                    f(&self.added[k])?;
                    k += 1;
                }
                if dead.peek() == Some(&&n.id) {
                    dead.next();
                    continue;
                }
                f(page.name(n))?;
            }
        }
        for name in &self.added[k..] {
            f(name)?;
        }
        Ok(())
    }

    fn root(&self) -> Node {
        self.node(ROOT)
    }

    fn children(
        &self,
        node: Node,
        each: &mut dyn FnMut(&Row) -> io::Result<()>,
        kids: &mut Vec<(Node, u32)>,
    ) -> io::Result<()> {
        self.go_on()?;
        match node {
            Node::Shadow(f) => {
                let mut living = Vec::new();
                self.view.living_rows_into(f, &mut living);
                for &(id, r) in &living {
                    let (_, found) = self.view.row(r);
                    let name = *self
                        .shadow_ids
                        .get(&id)
                        .ok_or_else(|| io::Error::other("a name of the changes is missing"))?;
                    each(&Row {
                        name,
                        is_dir: found.is_dir,
                        size: found.size,
                        modified: found.modified,
                        extra: found.extra,
                    })?;
                    if let Some(k) = found.folder {
                        kids.push((self.node(k), name));
                    }
                }
                Ok(())
            }
            Node::File(t) => {
                let (lo, hi) = self.group(t);
                let size = self.folder(t).3;
                let mut k = t + 1;
                let tiny = self.tiny;
                let sec = &tiny.row_sec;
                let pages = sec.pages();
                // The page being read: its number, first row, end and head.
                let mut cur: Option<(u64, u64, u64, super::pack::Cols)> = None;
                for r in lo..hi {
                    let rec = {
                        let mut rd = self.read.borrow_mut();
                        if !cur.is_some_and(|(_, first, end, _)| first <= r && r < end) {
                            let p = sec.page_of(r);
                            let b = rd.rows.page(tiny, sec.at, pages, p);
                            let c = tiny.cols_of(sec, p, b);
                            cur = Some((p, sec.first(p), sec.first(p + 1), c));
                        }
                        let (p, first, _, c) = cur.expect("a page");
                        let b = rd.rows.page(tiny, sec.at, pages, p);
                        tiny.rec_in(&c, b, (r - first) as usize)
                    };
                    let name = self.renumber(rec.name);
                    each(&Row {
                        name,
                        is_dir: rec.is_dir,
                        size: rec.size,
                        modified: rec.modified,
                        extra: rec.extra(),
                    })?;
                    if rec.is_dir {
                        let bad = || io::Error::other("the file's folders do not add up");
                        if k >= t + size {
                            return Err(bad());
                        }
                        let (_, _, kname, ksize) = self.folder(k);
                        if kname != rec.name {
                            return Err(bad());
                        }
                        kids.push((Node::File(k), name));
                        k += ksize;
                    }
                }
                if tiny.damaged() {
                    return Err(io::Error::other("a page of the tiny file failed its check"));
                }
                Ok(())
            }
        }
    }

    fn listed(&self, f: Node) -> Option<i64> {
        match f {
            Node::File(t) => self
                .listed
                .get(&t)
                .copied()
                .unwrap_or_else(|| self.tiny.listed(t)),
            Node::Shadow(f) => self.snap.listed(f),
        }
    }

    fn mark(&self) -> Option<Vec<u8>> {
        self.snap.mark().or(self.tiny.mark()).map(<[u8]>::to_vec)
    }

    fn folder_name(&self, f: Node, _: u32, out: &mut Vec<u8>) -> io::Result<()> {
        match f {
            Node::File(k) => self.path_name(k, out),
            Node::Shadow(f) => {
                let e = self
                    .view
                    .tree
                    .dir
                    .get(f)
                    .ok_or_else(|| io::Error::other("a folder of the changes is missing"))?;
                out.extend_from_slice(&self.view.name(e.name));
                Ok(())
            }
        }
    }
}

/// Write the tiny file of the file and changes in `view` (see `TinyLive::freeze`).
pub(crate) fn write(
    frozen: &super::live::Frozen,
    source: u64,
    dir: Option<(&Path, &str)>,
    grant: usize,
    stop: Option<&AtomicBool>,
) -> io::Result<(TinyWritten, Option<Vec<u8>>)> {
    let mut src = LiveSource::new(
        &frozen.view,
        &frozen.imported,
        &frozen.copied,
        &frozen.listed,
    )?;
    src.stop = stop;
    let identity = match &frozen.identity {
        Some(id) => id.clone(),
        None => frozen.view.tiny.identity().to_vec(),
    };
    build(&src, source, &identity, dir, grant)
}
