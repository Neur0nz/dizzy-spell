use crate::clip::Clip;
use crate::core::{Color, Rectangle, Size};
use crate::damage;
use crate::graphics::compositor::{self, Information};
use crate::graphics::error::{self, Error};
use crate::graphics::{self, Shell, Viewport};
use crate::{Layer, Renderer, Settings};

use std::collections::VecDeque;
use std::num::NonZeroU32;

pub struct Compositor {
    context: softbuffer::Context<Box<dyn compositor::Display>>,
    settings: Settings,
}

pub struct Surface {
    window: softbuffer::Surface<
        Box<dyn compositor::Display>,
        Box<dyn compositor::Window>,
    >,
    clip: Clip,
    layer_stack: VecDeque<Vec<Layer>>,
    background_color: Color,
    /// The fonts the window was last drawn with (dizzy-spell patch).
    fonts: graphics::text::Version,
    max_age: u8,
}

impl crate::graphics::Compositor for Compositor {
    type Renderer = Renderer;
    type Surface = Surface;

    async fn with_backend(
        settings: graphics::Settings,
        display: impl compositor::Display,
        _compatible_window: impl compositor::Window,
        _shell: Shell,
        backend: Option<&str>,
    ) -> Result<Self, Error> {
        match backend {
            None | Some("tiny-skia") | Some("tiny_skia") => {
                Ok(new(settings.into(), display))
            }
            Some(backend) => Err(Error::GraphicsAdapterNotFound {
                backend: "tiny-skia",
                reason: error::Reason::DidNotMatch {
                    preferred_backend: backend.to_owned(),
                },
            }),
        }
    }

    fn create_renderer(&self) -> Self::Renderer {
        Renderer::new(
            self.settings.default_font,
            self.settings.default_text_size,
        )
    }

    fn create_surface<W: compositor::Window + Clone>(
        &mut self,
        window: W,
        width: u32,
        height: u32,
    ) -> Self::Surface {
        let window = softbuffer::Surface::new(
            &self.context,
            Box::new(window.clone()) as _,
        )
        .expect("Create softbuffer surface for window");

        let mut surface = Surface {
            window,
            clip: Clip::new(1, 1),
            layer_stack: VecDeque::new(),
            background_color: Color::BLACK,
            fonts: graphics::text::current_version(),
            max_age: 0,
        };

        if width > 0 && height > 0 {
            self.configure_surface(&mut surface, width, height);
        }

        surface
    }

    fn configure_surface(
        &mut self,
        surface: &mut Self::Surface,
        width: u32,
        height: u32,
    ) {
        surface
            .window
            .resize(
                NonZeroU32::new(width).expect("Non-zero width"),
                NonZeroU32::new(height).expect("Non-zero height"),
            )
            .expect("Resize surface");

        surface.clip = Clip::new(width, height);
        surface.layer_stack.clear();
    }

    fn information(&self) -> Information {
        Information {
            adapter: String::from("CPU"),
            backend: String::from("tiny-skia"),
        }
    }

    fn present(
        &mut self,
        renderer: &mut Self::Renderer,
        surface: &mut Self::Surface,
        viewport: &Viewport,
        background_color: Color,
        on_pre_present: impl FnOnce(),
    ) -> Result<(), compositor::SurfaceError> {
        present(
            renderer,
            surface,
            viewport,
            background_color,
            on_pre_present,
        )
    }

    fn screenshot(
        &mut self,
        renderer: &mut Self::Renderer,
        viewport: &Viewport,
        background_color: Color,
    ) -> Vec<u8> {
        screenshot(renderer, viewport, background_color)
    }
}

pub fn new(
    settings: Settings,
    display: impl compositor::Display,
) -> Compositor {
    #[allow(unsafe_code)]
    let context = softbuffer::Context::new(Box::new(display) as _)
        .expect("Create softbuffer context");

    Compositor { context, settings }
}

pub fn present(
    renderer: &mut Renderer,
    surface: &mut Surface,
    viewport: &Viewport,
    background_color: Color,
    on_pre_present: impl FnOnce(),
) -> Result<(), compositor::SurfaceError> {
    let physical_size = viewport.physical_size();

    let mut buffer = surface
        .window
        .buffer_mut()
        .map_err(|_| compositor::SurfaceError::Lost)?;

    // Text may look different with a font that has just been loaded, though it says the same.
    let fonts = graphics::text::current_version();

    if surface.fonts != fonts {
        surface.fonts = fonts;
        surface.layer_stack.clear();
    }

    let last_layers = {
        let age = buffer.age();

        surface.max_age = surface.max_age.max(age);
        surface.layer_stack.truncate(surface.max_age as usize);

        if age > 0 {
            surface.layer_stack.get(age as usize - 1)
        } else {
            None
        }
    };

    let damage = last_layers
        .and_then(|last_layers| {
            (surface.background_color == background_color)
                .then(|| layers_damage(last_layers, renderer.layers()))
        })
        .unwrap_or_else(|| vec![Rectangle::with_size(viewport.logical_size())]);

    if damage.is_empty() {
        if let Some(last_layers) = last_layers {
            surface.layer_stack.push_front(last_layers.clone());
        }
    } else {
        surface.layer_stack.push_front(renderer.layers().to_vec());
        surface.background_color = background_color;

        let damage = damage::group(
            damage,
            Rectangle::with_size(viewport.logical_size()),
        );

        let mut pixels = tiny_skia::PixmapMut::from_bytes(
            bytemuck::cast_slice_mut(&mut buffer),
            physical_size.width,
            physical_size.height,
        )
        .expect("Create pixel map");

        renderer.draw(
            &mut pixels,
            &mut surface.clip,
            viewport,
            &damage,
            background_color,
        );
    }

    on_pre_present();
    buffer.present().map_err(|_| compositor::SurfaceError::Lost)
}

/// The regions in which two frames differ. A layer is the same one in both when its bounds are.
fn layers_damage(previous: &[Layer], current: &[Layer]) -> Vec<Rectangle> {
    let mut pairs = Vec::new();
    let mut alone = Vec::new();

    damage::align(
        previous,
        current,
        |a, b| a.bounds == b.bounds,
        |a, b| pairs.push((a, b)),
        |layer| alone.push(layer),
    );

    pairs
        .into_iter()
        .flat_map(|(a, b)| Layer::damage(a, b))
        .chain(alone.into_iter().flat_map(Layer::contents))
        .collect()
}

pub fn screenshot(
    renderer: &mut Renderer,
    viewport: &Viewport,
    background_color: Color,
) -> Vec<u8> {
    let size = viewport.physical_size();

    let mut offscreen_buffer: Vec<u32> =
        vec![0; size.width as usize * size.height as usize];

    let mut clip = Clip::new(size.width, size.height);

    renderer.draw(
        &mut tiny_skia::PixmapMut::from_bytes(
            bytemuck::cast_slice_mut(&mut offscreen_buffer),
            size.width,
            size.height,
        )
        .expect("Create offscreen pixel map"),
        &mut clip,
        viewport,
        &[Rectangle::with_size(Size::new(
            size.width as f32,
            size.height as f32,
        ))],
        background_color,
    );

    offscreen_buffer.iter().fold(
        Vec::with_capacity(offscreen_buffer.len() * 4),
        |mut acc, pixel| {
            const A_MASK: u32 = 0xFF_00_00_00;
            const R_MASK: u32 = 0x00_FF_00_00;
            const G_MASK: u32 = 0x00_00_FF_00;
            const B_MASK: u32 = 0x00_00_00_FF;

            let a = ((A_MASK & pixel) >> 24) as u8;
            let r = ((R_MASK & pixel) >> 16) as u8;
            let g = ((G_MASK & pixel) >> 8) as u8;
            let b = (B_MASK & pixel) as u8;

            acc.extend([r, g, b, a]);
            acc
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "image")]
    use crate::core::image::{self, Renderer as _};
    use crate::core::renderer::Quad;
    use crate::core::text::{self, Paragraph as _, Renderer as _};
    use crate::core::{
        Border, Font, Pixels, Point, Renderer as _, Size, Text, alignment,
    };
    use crate::graphics::text::{Paragraph, font_system};

    const SIZE: Size = Size::new(300.0, 220.0);
    const FONT: Font = Font::with_name("IBM Plex Sans");

    /// The window's own font: without one the texts here would draw nothing.
    fn load_font() {
        static LOADED: std::sync::Once = std::sync::Once::new();

        LOADED.call_once(|| {
            let font = std::fs::read(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../crates/ui/fonts/IBMPlexSans-Regular.ttf"
            ))
            .expect("Read the window's font");

            font_system()
                .write()
                .expect("Write font system")
                .load_font(font.into());
        });
    }

    fn text<Content>(content: Content) -> Text<Content> {
        Text {
            content,
            bounds: Size::INFINITE,
            size: Pixels(13.0),
            line_height: text::LineHeight::default(),
            font: FONT,
            align_x: text::Alignment::Default,
            align_y: alignment::Vertical::Top,
            shaping: text::Shaping::Basic,
            wrapping: text::Wrapping::None,
        }
    }

    fn paragraph(content: &str) -> Paragraph {
        load_font();
        Paragraph::with_text(text(content))
    }

    fn quad(
        renderer: &mut Renderer,
        bounds: Rectangle,
        radius: f32,
        color: Color,
    ) {
        renderer.fill_quad(
            Quad {
                bounds,
                border: Border {
                    radius: radius.into(),
                    width: if radius > 5.0 { 1.0 } else { 0.0 },
                    color: Color::from_rgb8(90, 90, 90),
                },
                ..Quad::default()
            },
            color,
        );
    }

    /// Draws `steps` frames over one another, only what changed, and each whole, at several
    /// scales; they must look the same. Returns how many pixels were not the background.
    fn compare(steps: usize, scene: impl Fn(&mut Renderer, usize)) -> usize {
        let mut ink = 0;

        for scale in [1.0, 1.25, 1.5, 3.0] {
            let (width, height) =
                ((SIZE.width * scale) as u32, (SIZE.height * scale) as u32);
            let viewport =
                Viewport::with_physical_size(Size::new(width, height), scale);
            let whole = Rectangle::with_size(viewport.logical_size());
            let mut renderer = Renderer::new(FONT, Pixels(13.0));
            let mut clip = Clip::new(width, height);
            let mut screen = tiny_skia::Pixmap::new(width, height).unwrap();
            let mut last: Option<Vec<Layer>> = None;

            for step in 0..steps {
                renderer.reset(whole);
                scene(&mut renderer, step);

                let damage = match &last {
                    Some(last) => damage::group(
                        layers_damage(last, renderer.layers()),
                        whole,
                    ),
                    None => vec![whole],
                };
                last = Some(renderer.layers().to_vec());

                let mut full = tiny_skia::Pixmap::new(width, height).unwrap();
                for (pixels, damage) in
                    [(&mut screen, &damage[..]), (&mut full, &[whole][..])]
                {
                    renderer.draw(
                        &mut pixels.as_mut(),
                        &mut clip,
                        &viewport,
                        damage,
                        Color::WHITE,
                    );
                }

                let off = screen
                    .data()
                    .iter()
                    .zip(full.data())
                    .map(|(a, b)| a.abs_diff(*b))
                    .max();
                // An edge masked or not may round its blend either way.
                assert!(off <= Some(3), "scale {scale}, step {step}: {off:?}");
                ink += full.data().iter().filter(|c| **c != 255).count();
            }
        }

        ink
    }

    /// A list that scrolls, with a row under the pointer, and a menu over it or not.
    #[test]
    fn a_partial_redraw_is_the_same_as_a_full_one() {
        let rows: Vec<Paragraph> = (0..40)
            .map(|i| paragraph(&format!("row {}", 10 + i)))
            .collect();
        assert!(rows[0].min_bounds().width > 20.0);

        let list =
            Rectangle::new(Point::new(10.6, 20.5), Size::new(250.0, 180.3));

        let _ = compare(30, |renderer, step| {
            // By part of a row, by whole rows, and not at all.
            let scroll = [0.0, 3.25, 21.5, 43.0, 43.0, 50.0][step % 6];
            let window = Rectangle::with_size(SIZE);

            quad(renderer, window, 0.0, Color::from_rgb8(250, 250, 250));

            renderer.with_layer(list, |renderer| {
                quad(renderer, list, 6.0, Color::from_rgb8(240, 240, 245));

                for (i, row) in rows.iter().enumerate() {
                    let y = 20.5 + i as f32 * 21.5 - scroll;
                    let bounds = Rectangle::new(
                        Point::new(10.6, y),
                        Size::new(240.0, 20.0),
                    );

                    if i == step * 7 % 11 {
                        quad(
                            renderer,
                            bounds,
                            4.0,
                            Color::from_rgb8(120, 130, 250),
                        );
                    }
                    if i % 3 == 0 {
                        let mark = Rectangle {
                            width: 30.0,
                            ..bounds
                        };
                        let color = Color::from_rgba8(255, 220, 90, 0.5);
                        quad(renderer, mark, 0.0, color);
                    }

                    renderer.fill_paragraph(
                        row,
                        Point::new(16.0, y + 1.0),
                        Color::from_rgb8(20, 20, 30),
                        list,
                    );
                }
            });

            if step % 5 > 2 {
                let menu = Rectangle::new(
                    Point::new(120.0, 40.0),
                    Size::new(150.0, 90.0),
                );
                renderer.with_layer(menu, |renderer| {
                    quad(renderer, menu, 8.0, Color::WHITE);
                    renderer.fill_paragraph(
                        &rows[0],
                        Point::new(130.0, 50.0),
                        Color::BLACK,
                        menu,
                    );
                });
            }
        });
    }

    /// Numbers that end at their position, as a sheet's do.
    #[test]
    fn text_aligned_to_its_end_leaves_nothing_behind() {
        load_font();

        let ink = compare(6, |renderer, step| {
            let cell =
                Rectangle::new(Point::new(40.0, 30.0), Size::new(90.0, 24.0));

            for (align_x, x) in [
                (text::Alignment::Right, cell.x + cell.width),
                (text::Alignment::Center, cell.center_x()),
            ] {
                renderer.fill_text(
                    Text {
                        bounds: cell.size(),
                        align_x,
                        align_y: alignment::Vertical::Center,
                        ..text(
                            ["1234567", "88", "8888888"][step % 3].to_owned(),
                        )
                    },
                    Point::new(x, cell.center_y()),
                    Color::BLACK,
                    cell,
                );
            }
        });
        assert!(ink > 0);
    }

    /// An italic heading, whose last letter leans out of its box, come and gone.
    #[test]
    fn a_slanted_letter_leaves_nothing_behind() {
        load_font();

        let heading = Paragraph::with_text(Text {
            content: "Tariff",
            size: Pixels(40.0),
            font: Font {
                style: crate::core::font::Style::Italic,
                ..FONT
            },
            ..text("")
        });
        let ink = compare(4, |renderer, step| {
            if step % 2 == 0 {
                renderer.fill_paragraph(
                    &heading,
                    Point::new(30.0, 10.0),
                    Color::BLACK,
                    Rectangle::with_size(SIZE),
                );
            }
        });
        assert!(ink > 0);
    }

    /// Pictures larger and smaller than they are, moving over other things.
    #[test]
    #[cfg(feature = "image")]
    fn a_picture_that_moves_leaves_nothing_behind() {
        let picture = |side: u32| {
            let pixels: Vec<u8> = (0..side * side)
                .flat_map(|i| [(i * 7) as u8, (i * 3) as u8, 40, 255])
                .collect();
            image::Handle::from_rgba(side, side, pixels)
        };
        let (small, large) = (picture(16), picture(90));

        let ink = compare(12, |renderer, step| {
            let bounds = |x, side| {
                Rectangle::new(Point::new(x, 31.3), Size::new(side, side))
            };
            let clip = Rectangle::with_size(SIZE);
            let x = 20.0 + step as f32 * 3.7;

            renderer.draw_image((&small).into(), bounds(x, 64.0), clip);
            renderer.draw_image((&large).into(), bounds(170.2, 40.0), clip);
            // Something that changes beside the one that stands still.
            quad(
                renderer,
                Rectangle::new(Point::new(160.0, 31.0), Size::new(9.0, 9.0)),
                0.0,
                Color::from_rgb(step as f32 / 12.0, 0.0, 0.0),
            );
        });
        assert!(ink > 0);
    }

    /// A picture that cannot be read is left out, in every frame.
    #[test]
    #[cfg(feature = "image")]
    fn a_broken_picture_is_not_drawn() {
        let broken = image::Handle::from_rgba(9, 9, vec![0; 3]);

        let _ = compare(3, |renderer, step| {
            let bounds = Rectangle::new(
                Point::new(step as f32, 0.0),
                Size::new(20.0, 20.0),
            );
            renderer.draw_image(
                (&broken).into(),
                bounds,
                Rectangle::with_size(SIZE),
            );
        });
    }

    /// Two texts of the same size are not the same text.
    #[test]
    fn another_text_of_the_same_size_is_damage() {
        let (a, b) = (paragraph("11111"), paragraph("11111"));
        let frame = |row: &Paragraph| {
            let mut renderer = Renderer::new(FONT, Pixels(13.0));
            renderer.reset(Rectangle::with_size(SIZE));
            renderer.fill_paragraph(
                row,
                Point::ORIGIN,
                Color::BLACK,
                Rectangle::with_size(SIZE),
            );
            renderer.layers().to_vec()
        };
        let (first, same, other) = (frame(&a), frame(&a), frame(&b));

        assert!(layers_damage(&first, &same).is_empty());
        assert!(!layers_damage(&first, &other).is_empty());
    }
}
