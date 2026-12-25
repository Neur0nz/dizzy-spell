//! The decoded pages kept from one scan to the next.

use std::sync::{Arc, Mutex};

/// A decoded page as `scan_arena` reads it, with each name's start. A page the cache drops is
/// refilled with the next one decoded (`CompressedNames::decoded`).
#[derive(Default)]
pub(crate) struct Decoded {
    pub(crate) out: Vec<u8>,
    pub(super) rank: Vec<u32>,
    /// Each name's start in `out`, and one more element past the last name.
    pub(super) starts: Vec<u32>,
    pub(super) len: usize,
}

/// One cache slot: the page it holds, decoded.
pub(super) type Slot = Mutex<Option<(u32, Arc<Decoded>)>>;

/// Recently decoded pages, so that the next keystroke of a query, which scans the same pages
/// or fewer, does not decode them again. Direct mapped: page `p` lives in slot `p % slots`, so
/// a scan over more pages than there are slots keeps the share that fits instead of
/// evicting every page before its next use (as least-recently-used would on a repeated
/// sequential scan). No usage counters: names are read too evenly for them to pay.
pub(super) struct PageCache {
    pub(super) slots: Vec<Slot>,
}

impl PageCache {
    pub(super) fn new(slots: usize) -> PageCache {
        PageCache {
            slots: (0..slots).map(|_| Mutex::new(None)).collect(),
        }
    }

    fn slot(&self, p: usize) -> Option<&Slot> {
        (!self.slots.is_empty()).then(|| &self.slots[p % self.slots.len()])
    }

    pub(super) fn get(&self, p: usize) -> Option<Arc<Decoded>> {
        let slot = self.slot(p)?.lock().unwrap_or_else(|e| e.into_inner());
        match &*slot {
            Some((q, d)) if *q as usize == p => Some(d.clone()),
            _ => None,
        }
    }

    /// Keep `d` as page `p`; the page it replaces, if any.
    pub(super) fn put(&self, p: usize, d: Arc<Decoded>) -> Option<Arc<Decoded>> {
        let slot = self.slot(p)?;
        let old = slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace((p as u32, d));
        old.map(|(_, d)| d)
    }

    pub(super) fn clear(&self) {
        for slot in &self.slots {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    /// Heap bytes the cached pages hold.
    pub(super) fn bytes(&self) -> usize {
        self.slots
            .iter()
            .map(|s| {
                s.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .map_or(0, |(_, d)| {
                        d.out.capacity() + (d.rank.capacity() + d.starts.capacity()) * 4
                    })
            })
            .sum::<usize>()
            + self.slots.len() * std::mem::size_of::<Slot>()
    }
}
