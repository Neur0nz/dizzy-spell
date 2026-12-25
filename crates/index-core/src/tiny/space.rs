//! Folder sizes for the tiny profile, for the disk space window: the file keeps no totals, so
//! they are counted when the window asks, by one pass over the file's rows, and held only
//! while it is open.
//!
//! The rows are in tree order and the folders are numbered depth first, so the rows of the
//! folders go by in folder order, each folder's before those of everything beneath it. How many
//! of a folder's children are folders then says where its subtree ends, and the totals come out
//! of a stack no deeper than the tree: nothing but the rows is read (`Tiny::folder_totals`).
//!
//! The totals are the file's, so they outlive every change made after it was written. A live
//! view (`TinySpace`) corrects them: a folder's total is the file's, less what the view hides
//! beneath it (the children of a folder the shadow answers for, and what is gone), plus the
//! shadow's own total for the folder. That is exact, as a scoped search's count is.
//!
//! What is online only takes up no space (`crate::space`): it is counted beside the rest, in
//! the same pass.

use super::live::{LiveRow, TinyView};
use super::{Rec, Tiny, BLOCK_HEAD, PAGE};
use crate::ext::extension_of;
use crate::fold::fold_byte;
use crate::rows::QueryWatch;
use crate::sizes::FolderSizes;
use crate::space::{parted, OnlineSpace};
use crate::tree::FolderId;
use crate::ROOT;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::Arc;

/// The total size of the files beneath each folder of one tiny file (`Tiny::folder_totals`).
#[derive(Debug)]
pub struct TinyTotals {
    totals: FolderSizes,
    /// Of the files that are online only, which `totals` leaves out.
    online: FolderSizes,
    /// The file they were counted over (`Tiny::nonce`).
    nonce: u64,
}

impl TinyTotals {
    /// Whether these are the totals of `tiny`.
    pub fn are_of(&self, tiny: &Tiny) -> bool {
        self.nonce == tiny.nonce()
    }

    /// Heap bytes held.
    pub fn bytes(&self) -> usize {
        self.totals.bytes() + self.online.bytes()
    }

    fn of(&self, tiny: &Tiny, f: u32) -> TinySum {
        TinySum {
            bytes: self.totals.get(f),
            files: tiny.files_in(f),
            online: self.online.get(f),
        }
    }
}

/// A folder of a live view, by its number in the file and its ID in the shadow, whichever
/// it has: what lies beneath it is what the two hold together. Good for the view it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TinyFolder {
    file: Option<u32>,
    shadow: Option<FolderId>,
}

/// A child of a folder and what it takes up.
#[derive(Clone, Debug)]
pub struct TinyChild {
    pub row: LiveRow,
    pub name: Vec<u8>,
    /// A file's size, or the total of the files beneath a folder, without what is online only.
    pub size: u64,
    /// The size of it that is online only.
    pub online: u64,
    pub folder: Option<TinyFolder>,
}

/// The files with one extension beneath a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TinyExtSpace {
    /// Without the dot, ASCII letters lowercase; empty for the names without one.
    pub ext: Vec<u8>,
    pub files: u64,
    pub bytes: u64,
}

/// How much of each folder a search matched, as `MatchedSpace` over the full index: what a
/// folder's two halves say, together.
#[derive(Clone, Debug, Default)]
pub struct TinyMatched {
    /// The bytes of the matches of the file beneath each of its folders, and of the shadow's
    /// beneath each of the shadow's.
    file: HashMap<u32, u64>,
    shadow: HashMap<FolderId, u64>,
    /// The folders that matched. The file's as ranges of folder numbers, each with everything
    /// beneath it, apart and ascending.
    whole_file: Vec<(u32, u32)>,
    whole_shadow: HashSet<FolderId>,
}

impl TinyMatched {
    /// The range of folders that matched whole which holds folder `f` of the file.
    fn whole_range(&self, f: u32) -> Option<(u32, u32)> {
        let k = self.whole_file.partition_point(|&(lo, _)| lo <= f);
        self.whole_file[..k]
            .last()
            .copied()
            .filter(|&(_, hi)| f < hi)
    }
}

/// What lies beneath a folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TinySum {
    /// The size of the files, without those that are online only.
    pub bytes: u64,
    /// How many files, with those.
    pub files: u64,
    /// The size of the files that are online only.
    pub online: u64,
}

impl TinySum {
    fn plus(self, o: TinySum) -> TinySum {
        TinySum {
            bytes: self.bytes.wrapping_add(o.bytes),
            files: self.files + o.files,
            online: self.online.wrapping_add(o.online),
        }
    }

    fn less(self, o: TinySum) -> TinySum {
        TinySum {
            bytes: self.bytes.wrapping_sub(o.bytes),
            files: self.files.saturating_sub(o.files),
            online: self.online.wrapping_sub(o.online),
        }
    }
}

/// A live view with its folder totals.
pub struct TinySpace {
    view: Arc<TinyView>,
    totals: Arc<TinyTotals>,
    /// What the view hides of the file beneath each folder, for the folders with something
    /// hidden.
    less: HashMap<u32, TinySum>,
    /// What is online only of the shadow.
    online: Option<OnlineSpace>,
}

impl Tiny {
    /// The total size of the files beneath every folder of the file: one pass over its rows,
    /// which tells `watch` how far it got. `None` once `watch` is stopped, and for a damaged
    /// file.
    pub fn folder_totals(&self, watch: &QueryWatch) -> Option<TinyTotals> {
        /// A folder whose rows went by, with the child folders still to come beneath it.
        struct Open {
            folder: u32,
            left: u32,
            sum: Size,
        }
        /// The bytes that take up space, and those that are online only.
        type Size = (u64, u64);
        let plus = |a: Size, b: Size| (a.0.wrapping_add(b.0), a.1.wrapping_add(b.1));
        let mut totals = FolderSizes::default();
        let mut online = FolderSizes::default();
        let mut open: Vec<Open> = Vec::new();
        // Folder `next`'s own rows have all gone by: `sum` in its files, `kids` child folders.
        let mut next = 0u32;
        let mut close = |sum: Size, kids: u32| -> bool {
            if next > 0 {
                // It is the next child of the innermost folder still open.
                match open.last_mut() {
                    Some(o) => o.left -= 1,
                    None => return false,
                }
            }
            open.push(Open {
                folder: next,
                left: kids,
                sum,
            });
            next += 1;
            while let Some(o) = open.pop_if(|o| o.left == 0) {
                totals.set(o.folder, o.sum.0);
                online.set(o.folder, o.sum.1);
                if let Some(up) = open.last_mut() {
                    up.sum = plus(up.sum, o.sum);
                }
            }
            true
        };
        let (mut at, mut sum, mut kids) = (0u32, (0, 0), 0u32);
        let mut sound = true;
        self.each_row(0, self.rows, false, Some(watch), |_, rec| {
            if rec.parent != at {
                sound = rec.parent > at && close(sum, kids);
                at += 1;
                (sum, kids) = ((0, 0), 0);
                // The folders between hold nothing.
                while sound && at < rec.parent {
                    sound = close((0, 0), 0);
                    at += 1;
                }
                if !sound {
                    return ControlFlow::Break(());
                }
            }
            if rec.is_dir {
                kids += 1;
            } else {
                sum = plus(sum, parted(rec.flags, rec.size));
            }
            ControlFlow::Continue(())
        });
        if watch.stopped() {
            return None;
        }
        while sound && at < self.folders {
            sound = close(sum, kids);
            at += 1;
            (sum, kids) = ((0, 0), 0);
        }
        if !sound || !open.is_empty() {
            self.file.mark_damaged();
        }
        // A page that cannot be read holds no rows: the totals would be short by them.
        if self.damaged() {
            return None;
        }
        Some(TinyTotals {
            totals,
            online,
            nonce: self.nonce(),
        })
    }

    /// `f` with each of `rows`, ascending, and its record: each page of them read once.
    fn each_record(&self, rows: &[u64], mut f: impl FnMut(u64, &Rec)) {
        /// Rows whose pages are read ahead together: fewer pages than the smallest cache holds.
        const AHEAD: usize = 512;
        let s = &self.row_sec;
        for rows in rows.chunks(AHEAD) {
            self.rec_pages(rows);
            let mut at = 0;
            while at < rows.len() {
                let p = s.page_of(rows[at]);
                let (base, end) = (s.first(p), s.first(p + 1));
                let page = self.page(s.at, p);
                let c = self.cols_of(s, p, &page[..]);
                let n = rows[at..].partition_point(|&r| r < end).max(1);
                for &r in &rows[at..at + n] {
                    f(r, &self.rec_in(&c, &page[..], (r - base) as usize));
                }
                at += n;
            }
        }
    }

    /// The files beneath folder `f`.
    fn files_in(&self, f: u32) -> u64 {
        let (start, end, _, _, folders) = self.folder(f);
        (end - start).saturating_sub(folders as u64 - 1)
    }

    /// `f` with the extension of each file and the size it takes up among rows `lo..hi`, from the names in
    /// tree order and the records beside them, read in runs. Tells `watch` of `of` rows, `done`
    /// before these. False once `watch` is stopped.
    fn each_file(
        &self,
        (lo, hi): (u64, u64),
        watch: &QueryWatch,
        (done, of): (u64, u64),
        f: &mut impl FnMut(&[u8], u64),
    ) -> bool {
        /// Blocks of names read at a time, a page each.
        const BLOCKS: usize = 64;
        if lo >= hi {
            return true;
        }
        let fences = &self.block_fences;
        let mut b = fences.partition_point(|&x| x as u64 <= lo).max(1) - 1;
        let end = fences.partition_point(|&x| (x as u64) < hi);
        let mut sizes: Vec<u64> = Vec::new();
        while b < end {
            if watch.stopped() {
                return false;
            }
            let n = BLOCKS.min(end - b);
            let first = lo.max(fences[b] as u64);
            let last = fences.get(b + n).map_or(self.rows, |&x| x as u64).min(hi);
            sizes.clear();
            self.each_row(first, last, false, None, |_, rec| {
                sizes.push(parted(rec.flags, rec.size).0);
                ControlFlow::Continue(())
            });
            let pages = self.sweep(self.blocks_at, b as u64, n);
            for (k, page) in pages.chunks(PAGE).enumerate() {
                if page.len() < BLOCK_HEAD {
                    self.file.mark_damaged();
                    return true;
                }
                self.each_in_block((b + k) as u32, page, &mut |r, is_dir, name| {
                    if is_dir || r < first || r >= last {
                        return;
                    }
                    if let Some(&size) = sizes.get((r - first) as usize) {
                        f(extension_of(name).unwrap_or_default(), size);
                    }
                });
            }
            b += n;
            watch.tell(done + (last - lo), of);
        }
        true
    }
}

impl TinySpace {
    /// `view` with the totals of its file (`Tiny::folder_totals`); `None` for another file's.
    pub fn new(view: Arc<TinyView>, totals: Arc<TinyTotals>) -> Option<TinySpace> {
        if !totals.are_of(&view.tiny) {
            return None;
        }
        let tiny = &view.tiny;
        let mut less: HashMap<u32, TinySum> = HashMap::new();
        let gone = |f: u32| view.is_gone(f);
        let mut hide = |mut f: u32, sum: TinySum| loop {
            let l = less.entry(f).or_default();
            *l = l.plus(sum);
            // A parent's number is below its folders'; only a damaged file says otherwise.
            let up = tiny.folder(f).2;
            if up >= f {
                return;
            }
            f = up;
        };
        for &g in &view.gone {
            // One beneath another that is gone went with it.
            let parent = tiny.folder(g).2;
            if g != 0 && !gone(parent) {
                hide(parent, totals.of(tiny, g));
            }
        }
        for &f in &view.taken {
            if gone(f) {
                continue;
            }
            // The folder's own files: its total less its child folders'.
            let mut own = totals.of(tiny, f);
            for (k, _) in tiny.child_folders(f) {
                own = own.less(totals.of(tiny, k));
            }
            hide(f, own);
        }
        // The shadow is small.
        let online = view.snap.online_space(&QueryWatch::default());
        Some(TinySpace {
            view,
            totals,
            less,
            online,
        })
    }

    pub fn view(&self) -> &Arc<TinyView> {
        &self.view
    }

    /// The folder that holds everything.
    pub fn root(&self) -> TinyFolder {
        TinyFolder {
            file: Some(0),
            shadow: Some(ROOT),
        }
    }

    /// The folder at `components` below the root.
    pub fn folder(&self, components: &[&[u8]]) -> Option<TinyFolder> {
        let f = TinyFolder {
            file: self.view.tiny_folder(components),
            shadow: self.view.snap.folder_by_path(components),
        };
        (f.file.is_some() || f.shadow.is_some()).then_some(f)
    }

    /// The names from the root down to `folder`.
    pub fn path(&self, folder: TinyFolder) -> Vec<Vec<u8>> {
        let Some(f) = folder.file else {
            let shadow = folder.shadow.unwrap_or(ROOT);
            return self.view.snap.folder_names(shadow);
        };
        let path = self.view.tiny.folder_path(f);
        if path.is_empty() {
            return Vec::new();
        }
        let names = path.split(|&b| b == crate::SEP);
        names.map(<[u8]>::to_vec).collect()
    }

    /// What the files beneath `folder` take up, and how many there are.
    pub fn space(&self, folder: TinyFolder) -> TinySum {
        let mut sum = TinySum::default();
        if let Some(f) = folder.file {
            let less = self.less.get(&f).copied().unwrap_or_default();
            sum = self.totals.of(&self.view.tiny, f).less(less);
        }
        if let Some(f) = folder.shadow {
            let snap = &self.view.snap;
            let online = self.online.as_ref().map_or(0, |o| o.size(f));
            sum = sum.plus(TinySum {
                // A shadow nothing was put into has no totals counted.
                bytes: snap.folder_size(f).unwrap_or(0).wrapping_sub(online),
                files: snap.files_beneath(f).unwrap_or(0),
                online,
            });
        }
        sum
    }

    /// The children of `folder`, the largest first, those of one size in name order.
    pub fn children(&self, folder: TinyFolder) -> Vec<TinyChild> {
        let tiny = &self.view.tiny;
        let mut out: Vec<TinyChild> = Vec::new();
        // The file's child folders by name, for the shadow's copies of them.
        let mut beneath: HashMap<Vec<u8>, u32> = HashMap::new();
        let mut child = |row, name, (flags, size): (u8, u64), folder: Option<TinyFolder>| {
            let (size, online) = match folder.map(|f| self.space(f)) {
                Some(sum) => (sum.bytes, sum.online),
                None => parted(flags, size),
            };
            out.push(TinyChild {
                row,
                name,
                size,
                online,
                folder,
            })
        };
        if let Some(f) = folder.file {
            let taken = self.view.taken.binary_search(&f).is_ok();
            let first = tiny.group(f).0;
            for (i, (name, rec, k)) in tiny.children(f).into_iter().enumerate() {
                if !taken {
                    let folder = k.map(|k| TinyFolder {
                        file: Some(k),
                        shadow: None,
                    });
                    let size = (rec.flags, rec.size);
                    child(LiveRow::Tiny(first + i as u64), name, size, folder);
                } else if let Some(k) = k.filter(|&k| !self.view.is_gone(k)) {
                    beneath.insert(name, k);
                }
            }
        }
        let snap = &self.view.snap;
        for hit in folder
            .shadow
            .and_then(|f| snap.children(f))
            .unwrap_or_default()
        {
            let Some(e) = snap.entry(hit) else { continue };
            let name = e.name.to_vec();
            let folder = e.folder.map(|f| TinyFolder {
                file: beneath.get(&name).copied(),
                shadow: Some(f),
            });
            child(LiveRow::Shadow(hit), name, (e.extra.flags, e.size), folder);
        }
        out.sort_by_key(|c| std::cmp::Reverse(c.size));
        out
    }

    /// The files beneath `folder` by extension, the largest total first: one pass over the
    /// file's names and records beneath it, which tells `watch` how far it got. `None` once
    /// `watch` is stopped.
    pub fn by_extension(
        &self,
        folder: TinyFolder,
        watch: &QueryWatch,
    ) -> Option<Vec<TinyExtSpace>> {
        let mut sums: HashMap<Vec<u8>, (u64, u64)> = HashMap::new();
        let mut low: Vec<u8> = Vec::new();
        let mut add = |ext: &[u8], files: u64, bytes: u64| {
            low.clear();
            low.extend(ext.iter().map(|&b| fold_byte(b)));
            let sum = match sums.get_mut(&low) {
                Some(s) => s,
                None => sums.entry(low.clone()).or_default(),
            };
            sum.0 = sum.0.wrapping_add(bytes);
            sum.1 += files;
        };
        if let Some(f) = folder.file {
            let (lo, hi, _, _, _) = self.view.tiny.folder(f);
            // The rows between the hidden stretches.
            let mut at = lo;
            let hidden = self.view.hidden.iter().copied();
            for (a, b) in hidden.chain([(hi, hi)]) {
                let (a, b) = (a.clamp(at, hi), b.clamp(at, hi));
                let mut read = |ext: &[u8], size: u64| add(ext, 1, size);
                let tiny = &self.view.tiny;
                if !tiny.each_file((at, a), watch, (at - lo, hi - lo), &mut read) {
                    return None;
                }
                at = b;
            }
        }
        if let Some(f) = folder.shadow {
            let snap = &self.view.snap;
            for x in snap.space_by_extension(f, watch)? {
                add(snap.extension(x.ext), x.files, x.bytes);
            }
        }
        let mut out: Vec<TinyExtSpace> = sums
            .into_iter()
            .map(|(ext, (bytes, files))| TinyExtSpace { ext, files, bytes })
            .collect();
        out.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.ext.cmp(&b.ext)));
        Some(out)
    }

    /// How much of every folder `rows` take up, each file once: `rows` are a search's matches
    /// in this view, all of them. Each one's record is read back.
    pub fn matched(&self, rows: &[LiveRow]) -> TinyMatched {
        let (tiny, snap) = (&self.view.tiny, &self.view.snap);
        let mut out = TinyMatched::default();

        // The shadow's folders that matched, and the parents of its matches.
        let mut in_shadow: Vec<(FolderId, u64, Option<FolderId>)> = Vec::new();
        for r in rows {
            let LiveRow::Shadow(hit) = *r else { continue };
            let Some(e) = snap.entry(hit) else { continue };
            let size = parted(e.extra.flags, e.size).0;
            in_shadow.push((e.parent, size, e.folder));
            out.whole_shadow.extend(e.folder);
        }
        // The file's: child folders come in the order of the rows, so one walk over those of
        // a parent finds all of its matches among them.
        let mut in_file: Vec<u64> = rows
            .iter()
            .filter_map(|r| match r {
                LiveRow::Tiny(r) => Some(*r),
                LiveRow::Shadow(_) => None,
            })
            .collect();
        in_file.sort_unstable();
        let mut files: Vec<(u32, u64)> = Vec::new();
        let mut folders: Vec<u32> = Vec::new();
        let mut kids = (0, tiny.child_folders(0));
        tiny.each_record(&in_file, |_, rec| {
            if !rec.is_dir {
                let size = parted(rec.flags, rec.size).0;
                match files.last_mut().filter(|f| f.0 == rec.parent) {
                    Some(f) => f.1 = f.1.wrapping_add(size),
                    None => files.push((rec.parent, size)),
                }
                return;
            }
            if kids.0 != rec.parent {
                kids = (rec.parent, tiny.child_folders(rec.parent));
            }
            let found = kids.1.find(|&(_, name)| name == rec.name);
            folders.extend(found.map(|(f, _)| f));
        });

        // Whether a folder above `f`, or `f`, matched.
        let whole_shadow = |f: FolderId| self.shadow_above(f, |f| out.whole_shadow.contains(&f));
        let mut sums: Vec<(FolderId, u64)> = Vec::new();
        let mut whole = folders.clone();
        for (parent, size, folder) in in_shadow {
            let itself = folder.map(|f| {
                let names = snap.folder_names(f);
                let names: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
                TinyFolder {
                    file: self.view.tiny_folder(&names),
                    shadow: Some(f),
                }
            });
            whole.extend(itself.and_then(|f| f.file));
            if !whole_shadow(parent) {
                sums.push((parent, itself.map_or(size, |f| self.space(f).bytes)));
            }
        }
        for (parent, sum) in sums {
            self.shadow_above(parent, |f| {
                let s = out.shadow.entry(f).or_default();
                *s = s.wrapping_add(sum);
                false
            });
        }

        whole.sort_unstable();
        for f in whole {
            if out.whole_file.last().is_none_or(|&(_, hi)| f >= hi) {
                out.whole_file.push((f, f + tiny.folder(f).4));
            }
        }
        // What lies in each folder itself, then handed up from the last folder to the root:
        // a folder's number is above its parent's.
        let mut own: BTreeMap<u32, u64> = BTreeMap::new();
        let tops = folders
            .into_iter()
            .filter(|&f| out.whole_range(f).is_some_and(|(lo, _)| lo == f))
            .map(|f| {
                let itself = TinyFolder {
                    file: Some(f),
                    shadow: None,
                };
                (tiny.folder(f).2, self.space(itself).bytes)
            });
        let loose = files
            .into_iter()
            .filter(|&(f, _)| out.whole_range(f).is_none());
        for (parent, size) in tops.chain(loose) {
            let s = own.entry(parent).or_default();
            *s = s.wrapping_add(size);
        }
        while let Some((f, sum)) = own.pop_last() {
            out.file.insert(f, sum);
            let up = tiny.folder(f).2;
            if up < f {
                let s = own.entry(up).or_default();
                *s = s.wrapping_add(sum);
            }
        }
        out
    }

    /// `test` on the shadow's folder `f` and those above it, up to the root, until one passes:
    /// whether one did.
    fn shadow_above(&self, mut f: FolderId, mut test: impl FnMut(FolderId) -> bool) -> bool {
        loop {
            if test(f) {
                return true;
            }
            match self.view.snap.parent_of(f) {
                Some(p) if f != ROOT => f = p,
                _ => return false,
            }
        }
    }

    /// Whether `folder` matched or lies beneath a folder that did.
    pub fn matched_whole(&self, m: &TinyMatched, folder: TinyFolder) -> bool {
        let shadow = |f| self.shadow_above(f, |f| m.whole_shadow.contains(&f));
        folder.file.is_some_and(|f| m.whole_range(f).is_some())
            || (!m.whole_shadow.is_empty() && folder.shadow.is_some_and(shadow))
    }

    /// The bytes beneath `folder` that matched, the whole total of a folder that matched or
    /// lies beneath one that did.
    pub fn matched_size(&self, m: &TinyMatched, folder: TinyFolder) -> u64 {
        if self.matched_whole(m, folder) {
            return self.space(folder).bytes;
        }
        let by_file = folder.file.and_then(|f| m.file.get(&f)).copied();
        let by_shadow = folder.shadow.and_then(|f| m.shadow.get(&f)).copied();
        let sum = by_file.unwrap_or(0);
        sum.wrapping_add(by_shadow.unwrap_or(0))
    }
}
