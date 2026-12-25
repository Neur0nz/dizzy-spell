//! The clip everything is drawn through: always one rectangle (dizzy-spell patch).
use crate::core::Rectangle;

/// A clip rectangle, and the mask `tiny-skia` wants for shapes that cross its edge.
///
/// Upstream kept only the mask: it cleared the whole window's mask and filled the rectangle
/// for every layer in every damaged region, and for every text that crossed an edge, whether
/// or not anything went on to use it. Here the mask is made when a shape asks for it, and only
/// the rectangle it last held is cleared.
#[derive(Debug)]
pub struct Clip {
    mask: tiny_skia::Mask,
    /// The pixels the mask lets through now.
    held: Pixels,
    /// The pixels asked for.
    wanted: Pixels,
}

/// Whole pixels: from the first corner up to, but not including, the second.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pixels {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Clip {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            mask: tiny_skia::Mask::new(width, height)
                .expect("Create clip mask"),
            held: Pixels::default(),
            wanted: Pixels::default(),
        }
    }

    /// Clips to `bounds`: the pixels whose centre lies inside, as `tiny-skia` fills a
    /// rectangle without anti-aliasing.
    pub fn set(&mut self, bounds: Rectangle) {
        let edge = |v: f32, limit: u32| {
            (v + 0.5).floor().clamp(0.0, limit as f32) as i32
        };
        let (width, height) = (self.mask.width(), self.mask.height());

        self.wanted = Pixels {
            left: edge(bounds.x, width),
            top: edge(bounds.y, height),
            right: edge(bounds.x + bounds.width, width),
            bottom: edge(bounds.y + bounds.height, height),
        };
    }

    pub fn pixels(&self) -> Pixels {
        self.wanted
    }

    /// The mask for a shape that covers `bounds`, unless all of it lies inside the clip. Its
    /// anti-aliased edge counts as the whole pixels it touches: a layer may start in the middle
    /// of one, and what is drawn there must not depend on how much of the window is redrawn.
    pub fn mask_for(&mut self, bounds: Rectangle) -> Option<&tiny_skia::Mask> {
        let clip = self.wanted;
        let inside = bounds.x.floor() >= clip.left as f32
            && bounds.y.floor() >= clip.top as f32
            && (bounds.x + bounds.width).ceil() <= clip.right as f32
            && (bounds.y + bounds.height).ceil() <= clip.bottom as f32;

        (!inside).then(|| self.mask())
    }

    pub fn mask(&mut self) -> &tiny_skia::Mask {
        if self.held != self.wanted {
            self.fill(self.held, 0);
            self.fill(self.wanted, 255);
            self.held = self.wanted;
        }

        &self.mask
    }

    fn fill(&mut self, pixels: Pixels, value: u8) {
        if pixels.right <= pixels.left {
            return;
        }

        let width = self.mask.width() as usize;
        let data = self.mask.data_mut();

        for y in pixels.top..pixels.bottom {
            let row = y as usize * width;
            data[row + pixels.left as usize..row + pixels.right as usize]
                .fill(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mask_is_what_tiny_skia_would_fill() {
        let mut clip = Clip::new(60, 40);

        for i in 0..400 {
            let i = i as f32;
            let bounds = Rectangle {
                x: (i * 1.37) % 50.0 - 3.0,
                y: (i * 0.73) % 33.0 - 2.0,
                width: 1.0 + (i * 2.11) % 30.0,
                height: 1.0 + (i * 3.3) % 20.0,
            };

            clip.set(bounds);

            let mut expected = tiny_skia::Mask::new(60, 40).unwrap();
            expected.fill_path(
                &tiny_skia::PathBuilder::from_rect(
                    tiny_skia::Rect::from_xywh(
                        bounds.x,
                        bounds.y,
                        bounds.width,
                        bounds.height,
                    )
                    .unwrap(),
                ),
                tiny_skia::FillRule::EvenOdd,
                false,
                tiny_skia::Transform::default(),
            );

            assert!(clip.mask().data() == expected.data(), "{bounds:?}");
        }
    }
}
