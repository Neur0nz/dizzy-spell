use crate::core;

use guillotiere::{AtlasAllocator, Size};

pub struct Allocator {
    raw: AtlasAllocator,
    allocations: usize,
}

impl Allocator {
    const PADDING: u32 = 1;

    pub fn new(size: core::Size<u32>) -> Allocator {
        let raw = AtlasAllocator::new(Size::new(
            size.width as i32,
            size.height as i32,
        ));

        Allocator {
            raw,
            allocations: 0,
        }
    }

    pub fn allocate(&mut self, width: u32, height: u32) -> Option<Region> {
        let size = self.raw.size();

        // As much padding as there is room for, first at the far sides. One that leaves less than
        // a pixel's room at both starts at the atlas's own edge, where the sampler stops. Upstream
        // gave it none at the far side either, and what the texture held there showed in the
        // picture's edge (dizzy-spell patch).
        let pad = |side: u32, atlas: i32| {
            let room = (atlas as u32).saturating_sub(side);
            let far = room.min(Self::PADDING);
            ((room - far).min(Self::PADDING), far)
        };

        let (left, right) = pad(width, size.width);
        let (top, bottom) = pad(height, size.height);

        let mut allocation = self.raw.allocate(Size::new(
            (left + width + right) as i32,
            (top + height + bottom) as i32,
        ))?;

        allocation.rectangle.min.x += left as i32;
        allocation.rectangle.max.x -= right as i32;
        allocation.rectangle.min.y += top as i32;
        allocation.rectangle.max.y -= bottom as i32;

        self.allocations += 1;

        Some(Region {
            allocation,
            padding: [
                core::Size::new(left, top),
                core::Size::new(right, bottom),
            ],
        })
    }

    pub fn deallocate(&mut self, region: &Region) {
        self.raw.deallocate(region.allocation.id);

        self.allocations = self.allocations.saturating_sub(1);
    }

    pub fn is_empty(&self) -> bool {
        self.allocations == 0
    }

    pub fn allocations(&self) -> usize {
        self.allocations
    }
}

pub struct Region {
    allocation: guillotiere::Allocation,
    padding: [core::Size<u32>; 2],
}

impl Region {
    pub fn position(&self) -> (u32, u32) {
        let rectangle = &self.allocation.rectangle;

        (rectangle.min.x as u32, rectangle.min.y as u32)
    }

    pub fn size(&self) -> core::Size<u32> {
        let size = self.allocation.rectangle.size();

        core::Size::new(size.width as u32, size.height as u32)
    }

    pub fn padding(&self) -> [core::Size<u32>; 2] {
        self.padding
    }
}

impl std::fmt::Debug for Allocator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Allocator")
    }
}

impl std::fmt::Debug for Region {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Region")
            .field("id", &self.allocation.id)
            .field("rectangle", &self.allocation.rectangle)
            .finish()
    }
}
