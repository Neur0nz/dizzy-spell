use crate::core::Size;
use crate::core::image;
use crate::graphics;
use crate::image::atlas;

use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::{Arc, Weak};

pub type Image = graphics::image::Buffer;

/// Entry in cache corresponding to an image handle
#[derive(Debug)]
pub enum Memory {
    /// Image data on host
    Host(Image),
    /// Storage entry
    Device {
        entry: atlas::Entry,
        bind_group: Option<Arc<wgpu::BindGroup>>,
        allocation: Option<Weak<image::Memory>>,
    },
    Error(image::Error),
}

impl Memory {
    pub fn load(handle: &image::Handle) -> Self {
        match graphics::image::load(handle) {
            Ok(image) => Self::Host(image),
            Err(error) => Self::Error(error),
        }
    }

    pub fn dimensions(&self) -> Size<u32> {
        match self {
            Memory::Host(image) => {
                let (width, height) = image.dimensions();

                Size::new(width, height)
            }
            Memory::Device { entry, .. } => entry.size(),
            Memory::Error(_) => Size::new(1, 1),
        }
    }

    pub fn host(&self) -> Option<Image> {
        match self {
            Memory::Host(image) => Some(image.clone()),
            Memory::Device { .. } | Memory::Error(_) => None,
        }
    }
}

/// The pictures a window's renderer holds.
///
/// Upstream let one go only as a new one came, so the pages of a document stayed on the
/// graphics card, 5 MB each, until the next picture but one. This lets them go as they leave
/// the window. One scrolled out of view stays, up to [`AWAY`] of them: on its way back it would
/// be uploaded again, and its place be empty until then (dizzy-spell patch).
#[derive(Debug, Default)]
pub struct Cache {
    map: FxHashMap<image::Id, Memory>,
    /// The pictures measured or drawn since the window's last layout began.
    hits: FxHashSet<image::Id>,
    /// That layout (`graphics::layout`).
    layout: Option<u64>,
    /// Whether no trim came after it yet.
    laid_out: bool,
    /// The frame each picture was last drawn in, of those on the graphics card.
    drawn: FxHashMap<image::Id, u64>,
    /// How many frames were trimmed.
    frame: u64,
}

/// The most bytes of pictures out of view that stay on the graphics card: about ten pages of a
/// PDF as the preview draws them, or two or three on a wide pane.
const AWAY: u64 = 48 << 20;

impl Cache {
    pub fn get_mut(&mut self, handle: &image::Handle) -> Option<&mut Memory> {
        self.hit(handle);

        self.map.get_mut(&handle.id())
    }

    pub fn insert(&mut self, handle: &image::Handle, memory: Memory) {
        self.hit(handle);

        let _ = self.map.insert(handle.id(), memory);
    }

    pub fn contains(&self, handle: &image::Handle) -> bool {
        self.map.contains_key(&handle.id())
    }

    fn hit(&mut self, handle: &image::Handle) {
        self.note_layout();

        let _ = self.hits.insert(handle.id());

        if graphics::layout::current().is_none() {
            let _ = self.drawn.insert(handle.id(), self.frame);
        }
    }

    /// Notes that the window is being laid out, if it is, in which case all it has is measured
    /// from now on. To be called for whatever is measured, picture or not: a window whose last
    /// picture went still has icons.
    pub fn note_layout(&mut self) {
        let layout = graphics::layout::current();

        if layout.is_some() && layout != self.layout {
            self.layout = layout;
            self.laid_out = true;
            self.hits.clear();
        }
    }

    /// Takes out the pictures the window no longer has, at the end of a frame: if it was laid
    /// out since the last trim, those neither measured nor drawn since that layout began. In
    /// other frames only what is in view is measured, and what goes is what was out of view the
    /// longest, once that is more than [`AWAY`].
    ///
    /// `on_drop` gets what was kept of each.
    pub fn trim(&mut self, mut on_drop: impl FnMut(Memory)) {
        if std::mem::take(&mut self.laid_out) {
            let hits = &self.hits;

            Self::drop_all_but(
                &mut self.map,
                |id| hits.contains(id),
                &mut on_drop,
            );
        }

        let map = &self.map;
        self.drawn.retain(|id, _frame| map.contains_key(id));

        let mut away: Vec<(u64, image::Id, u64)> = self
            .drawn
            .iter()
            .filter(|(_id, frame)| **frame < self.frame)
            .filter_map(|(id, frame)| match self.map.get(id)? {
                Memory::Device { entry, .. } => {
                    let Size { width, height } = entry.size();
                    let bytes = u64::from(width) * u64::from(height) * 4;

                    Some((*frame, *id, bytes))
                }
                Memory::Host(_) | Memory::Error(_) => None,
            })
            .collect();

        if away.iter().map(|(.., bytes)| bytes).sum::<u64>() > AWAY {
            away.sort_unstable_by_key(|(frame, ..)| std::cmp::Reverse(*frame));

            let mut kept = 0;
            let far: FxHashSet<image::Id> = away
                .into_iter()
                .filter(|(.., bytes)| {
                    kept += bytes;
                    kept > AWAY
                })
                .map(|(_frame, id, _bytes)| id)
                .collect();

            Self::drop_all_but(&mut self.map, |id| !far.contains(id), on_drop);
        }

        self.frame += 1;
    }

    /// Takes out every picture, in the window or not.
    pub fn clear(&mut self, on_drop: impl FnMut(Memory)) {
        Self::drop_all_but(&mut self.map, |_id| false, on_drop);
    }

    fn drop_all_but(
        map: &mut FxHashMap<image::Id, Memory>,
        keep: impl Fn(&image::Id) -> bool,
        on_drop: impl FnMut(Memory),
    ) {
        map.extract_if(|id, memory| {
            // Retain active allocations
            let is_allocated = matches!(
                memory,
                Memory::Device {
                    allocation: Some(allocation),
                    ..
                } if allocation.strong_count() > 0
            );

            !is_allocated && !keep(id)
        })
        .inspect(|(id, _memory)| {
            log::debug!("Dropping image allocation: {id:?}");
        })
        .map(|(_id, memory)| memory)
        .for_each(on_drop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics::layout;

    fn picture() -> image::Handle {
        image::Handle::from_rgba(1, 1, vec![0; 4])
    }

    /// What a widget does as it is laid out or drawn, and a renderer as it draws.
    fn measure(cache: &mut Cache, handle: &image::Handle) {
        if !cache.contains(handle) {
            cache.insert(handle, Memory::load(handle));
        }

        assert!(cache.get_mut(handle).is_some());
    }

    /// Lays out a window with `pictures`, in view or not.
    fn lay_out(cache: &mut Cache, pictures: &[&image::Handle]) {
        layout::pass(|| pictures.iter().for_each(|p| measure(cache, p)));
    }

    /// Draws a frame with `pictures` in view; how many were let go after it.
    fn draw(cache: &mut Cache, pictures: &[&image::Handle]) -> usize {
        pictures.iter().for_each(|p| measure(cache, p));

        let mut dropped = 0;
        cache.trim(|_memory| dropped += 1);
        dropped
    }

    #[test]
    fn a_page_scrolled_out_of_view_is_kept() {
        let mut cache = Cache::default();
        let (first, second, third) = (picture(), picture(), picture());

        lay_out(&mut cache, &[&first, &second, &third]);
        assert_eq!(draw(&mut cache, &[&first]), 0);

        // Scrolled there and back, without a layout and with one.
        assert_eq!(draw(&mut cache, &[&first, &second]), 0);
        assert_eq!(draw(&mut cache, &[&third]), 0);
        assert_eq!(draw(&mut cache, &[&third]), 0);
        lay_out(&mut cache, &[&first, &second, &third]);
        assert_eq!(draw(&mut cache, &[&third]), 0);
        assert_eq!(draw(&mut cache, &[&first]), 0);

        assert!([&first, &second, &third].iter().all(|p| cache.contains(p)));
    }

    /// Has `handle` on the graphics card, as large as a page of `bytes`.
    fn upload(cache: &mut Cache, handle: &image::Handle, bytes: u64) {
        cache.insert(
            handle,
            Memory::Device {
                entry: atlas::Entry::Fragmented {
                    size: Size::new((bytes / 4) as u32, 1),
                    fragments: vec![],
                },
                bind_group: None,
                allocation: None,
            },
        );
    }

    #[test]
    fn pages_far_out_of_view_go_once_they_are_many() {
        let mut cache = Cache::default();
        let pages: Vec<_> = (0..8).map(|_| picture()).collect();
        let all: Vec<_> = pages.iter().collect();
        lay_out(&mut cache, &all);

        // Four fit beside the one in view.
        for (i, page) in pages.iter().enumerate() {
            upload(&mut cache, page, AWAY / 4);
            assert_eq!(draw(&mut cache, &[page]), usize::from(i > 4), "{i}");
        }
        assert!(pages[3..].iter().all(|page| cache.contains(page)));
        assert!(!pages[..3].iter().any(|page| cache.contains(page)));

        // Back over those that stayed, nothing goes and nothing is uploaded, and a layout,
        // which measures them all, changes neither.
        for page in pages[3..].iter().rev() {
            assert_eq!(draw(&mut cache, &[page]), 0);
        }
        lay_out(&mut cache, &all);
        assert_eq!(draw(&mut cache, &[&pages[3]]), 0);

        // What is in view stays, however large.
        upload(&mut cache, &pages[0], 2 * AWAY);
        assert_eq!(draw(&mut cache, &[&pages[0], &pages[3]]), 0);
        assert!(cache.contains(&pages[0]));
    }

    #[test]
    fn a_picture_that_left_the_window_goes_with_the_next_frame() {
        let mut cache = Cache::default();
        let (page, other) = (picture(), picture());

        lay_out(&mut cache, &[&page, &other]);
        assert_eq!(draw(&mut cache, &[&page]), 0);

        lay_out(&mut cache, &[&other]);
        assert_eq!(draw(&mut cache, &[]), 1);
        assert!(!cache.contains(&page));
        assert!(cache.contains(&other));

        // It leaves right after it was laid out, before any frame.
        lay_out(&mut cache, &[&page, &other]);
        lay_out(&mut cache, &[&other]);
        assert_eq!(draw(&mut cache, &[&other]), 1);
        assert!(!cache.contains(&page));

        // The window has no picture left, only an icon or two.
        layout::pass(|| cache.note_layout());
        assert_eq!(draw(&mut cache, &[]), 1);
        assert!(!cache.contains(&other));
    }

    #[test]
    fn a_menu_laid_out_by_itself_drops_nothing_under_it() {
        let mut cache = Cache::default();
        let (page, in_menu) = (picture(), picture());

        lay_out(&mut cache, &[&page]);
        assert_eq!(draw(&mut cache, &[&page]), 0);

        // As iced does for an overlay, at every event.
        measure(&mut cache, &in_menu);
        cache.note_layout();
        assert_eq!(draw(&mut cache, &[&in_menu]), 0);
        assert!(cache.contains(&page));

        // Closed, it goes with the next layout.
        lay_out(&mut cache, &[&page]);
        assert_eq!(draw(&mut cache, &[]), 1);
        assert!(cache.contains(&page));
    }

    #[test]
    fn a_window_that_hides_keeps_only_what_the_program_holds() {
        let mut cache = Cache::default();
        let (page, held) = (picture(), picture());
        lay_out(&mut cache, &[&page]);

        #[allow(unsafe_code)]
        let allocation = unsafe { image::allocate(&held, Size::new(1, 1)) };
        cache.insert(
            &held,
            Memory::Device {
                entry: atlas::Entry::Fragmented {
                    size: Size::new(1, 1),
                    fragments: vec![],
                },
                bind_group: None,
                allocation: Some(allocation.downgrade()),
            },
        );

        let mut dropped = 0;
        cache.clear(|_memory| dropped += 1);
        assert_eq!(dropped, 1);
        assert!(cache.contains(&held) && !cache.contains(&page));
    }
}
