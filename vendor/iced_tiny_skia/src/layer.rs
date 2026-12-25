use crate::Primitive;
use crate::core::renderer::Quad;
use crate::core::{
    self, Background, Color, Point, Rectangle, Svg, Transformation,
};
use crate::damage;
use crate::graphics::layer;
use crate::graphics::text::{Editor, Paragraph, Text};
use crate::graphics::{self, Image};

use std::sync::Arc;

pub type Stack = layer::Stack<Layer>;

#[derive(Debug, Clone)]
pub struct Layer {
    pub bounds: Rectangle,
    pub quads: Vec<(Quad, Background)>,
    pub primitives: Vec<Item<Primitive>>,
    pub images: Vec<Image>,
    pub text: Vec<Item<Text>>,
}

impl Layer {
    pub fn draw_quad(
        &mut self,
        mut quad: Quad,
        background: Background,
        transformation: Transformation,
    ) {
        quad.bounds = quad.bounds * transformation;
        self.quads.push((quad, background));
    }

    pub fn draw_paragraph(
        &mut self,
        paragraph: &Paragraph,
        position: Point,
        color: Color,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        let paragraph = Text::Paragraph {
            paragraph: paragraph.downgrade(),
            position,
            color,
            clip_bounds,
            transformation,
        };

        self.text.push(Item::Live(paragraph));
    }

    pub fn draw_editor(
        &mut self,
        editor: &Editor,
        position: Point,
        color: Color,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        let editor = Text::Editor {
            editor: editor.downgrade(),
            position,
            color,
            clip_bounds,
            transformation,
        };

        self.text.push(Item::Live(editor));
    }

    pub fn draw_text(
        &mut self,
        text: core::Text,
        position: Point,
        color: Color,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        let text = Text::Cached {
            content: text.content,
            bounds: Rectangle::new(position, text.bounds) * transformation,
            color,
            size: text.size * transformation.scale_factor(),
            line_height: text.line_height.to_absolute(text.size)
                * transformation.scale_factor(),
            font: text.font,
            align_x: text.align_x,
            align_y: text.align_y,
            shaping: text.shaping,
            clip_bounds: clip_bounds * transformation,
        };

        self.text.push(Item::Live(text));
    }

    pub fn draw_text_raw(
        &mut self,
        raw: graphics::text::Raw,
        transformation: Transformation,
    ) {
        let raw = Text::Raw {
            raw,
            transformation,
        };

        self.text.push(Item::Live(raw));
    }

    pub fn draw_text_group(
        &mut self,
        text: Vec<Text>,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        self.text
            .push(Item::Group(text, clip_bounds, transformation));
    }

    pub fn draw_text_cache(
        &mut self,
        text: Arc<[Text]>,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        self.text
            .push(Item::Cached(text, clip_bounds, transformation));
    }

    pub fn draw_image(&mut self, image: Image, transformation: Transformation) {
        match image {
            Image::Raster {
                image,
                bounds,
                clip_bounds,
            } => {
                self.draw_raster(image, bounds, clip_bounds, transformation);
            }
            Image::Vector {
                svg,
                bounds,
                clip_bounds,
            } => {
                self.draw_svg(svg, bounds, clip_bounds, transformation);
            }
        }
    }

    pub fn draw_raster(
        &mut self,
        image: core::Image,
        bounds: Rectangle,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        let image = Image::Raster {
            image: core::Image {
                border_radius: image.border_radius
                    * transformation.scale_factor(),
                ..image
            },
            bounds: bounds * transformation,
            clip_bounds: clip_bounds * transformation,
        };

        self.images.push(image);
    }

    pub fn draw_svg(
        &mut self,
        svg: Svg,
        bounds: Rectangle,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        let svg = Image::Vector {
            svg,
            bounds: bounds * transformation,
            clip_bounds: clip_bounds * transformation,
        };

        self.images.push(svg);
    }

    pub fn draw_primitive_group(
        &mut self,
        primitives: Vec<Primitive>,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        self.primitives.push(Item::Group(
            primitives,
            clip_bounds * transformation,
            transformation,
        ));
    }

    pub fn draw_primitive_cache(
        &mut self,
        primitives: Arc<[Primitive]>,
        clip_bounds: Rectangle,
        transformation: Transformation,
    ) {
        self.primitives.push(Item::Cached(
            primitives,
            clip_bounds * transformation,
            transformation,
        ));
    }

    /// The regions in which two frames of a layer with the same bounds differ.
    pub fn damage(previous: &Self, current: &Self) -> Vec<Rectangle> {
        let mut damage = Vec::new();
        let clip = current.bounds;

        damage::align(
            &previous.quads,
            &current.quads,
            |a, b| a == b,
            |_, _| {},
            |quad| damage.extend(quad_bounds(quad, clip)),
        );
        damage::align(
            &previous.text,
            &current.text,
            same_text,
            |_, _| {},
            |item| damage.extend(text_bounds(item, clip)),
        );
        damage::align(
            &previous.primitives,
            &current.primitives,
            same_primitives,
            |_, _| {},
            |item| damage.extend(primitive_bounds(item, clip)),
        );
        damage::align(
            &previous.images,
            &current.images,
            |a, b| a == b,
            |_, _| {},
            |image| damage.extend(image_bounds(image, clip)),
        );

        damage
    }

    /// Everything the layer draws, for a layer that is in only one of two frames.
    pub fn contents(&self) -> Vec<Rectangle> {
        let clip = self.bounds;

        self.quads
            .iter()
            .filter_map(|quad| quad_bounds(quad, clip))
            .chain(self.text.iter().flat_map(|item| text_bounds(item, clip)))
            .chain(
                self.primitives
                    .iter()
                    .flat_map(|item| primitive_bounds(item, clip)),
            )
            .chain(
                self.images
                    .iter()
                    .filter_map(|image| image_bounds(image, clip)),
            )
            .collect()
    }
}

/// How far a glyph's ink may reach outside its text's box, in logical pixels: a slanted "f" at
/// the end of an italic heading by a sixth of the text's size.
pub fn overhang(text: &Text) -> f32 {
    let size = match text {
        Text::Paragraph { paragraph, .. } => paragraph.size,
        Text::Cached { size, .. } => size.0,
        Text::Editor { .. } | Text::Raw { .. } => 0.0,
    };

    (size * 0.2).max(2.0)
}

fn quad_bounds(
    (quad, _): &(Quad, Background),
    clip: Rectangle,
) -> Option<Rectangle> {
    // The shadow is drawn around the quad.
    let shadow = quad.shadow;
    let bounds = if shadow.color.a > 0.0 {
        let around = quad.bounds.expand(shadow.blur_radius) + shadow.offset;
        quad.bounds.union(&around)
    } else {
        quad.bounds
    };

    bounds.expand(1.0).intersection(&clip)
}

fn text_bounds(item: &Item<Text>, clip: Rectangle) -> Vec<Rectangle> {
    item.as_slice()
        .iter()
        .filter_map(|text| {
            let bounds = text.visible_bounds()?.expand(overhang(text));

            (bounds * item.transformation()).intersection(&clip)
        })
        .collect()
}

fn same_text(a: &Item<Text>, b: &Item<Text>) -> bool {
    a.transformation() == b.transformation()
        && a.clip_bounds() == b.clip_bounds()
        && a.as_slice() == b.as_slice()
}

fn primitive_bounds(item: &Item<Primitive>, clip: Rectangle) -> Vec<Rectangle> {
    let bounds = match item {
        Item::Live(primitive) => vec![primitive.visible_bounds()],
        Item::Group(primitives, group_bounds, transformation) => primitives
            .as_slice()
            .iter()
            .map(Primitive::visible_bounds)
            .map(|bounds| bounds * *transformation)
            .filter_map(|bounds| bounds.intersection(group_bounds))
            .collect(),
        Item::Cached(_primitives, bounds, _transformation) => vec![*bounds],
    };

    bounds
        .into_iter()
        .filter_map(|bounds| bounds.intersection(&clip))
        .collect()
}

fn same_primitives(a: &Item<Primitive>, b: &Item<Primitive>) -> bool {
    match (a, b) {
        (
            Item::Cached(cache_a, bounds_a, transformation_a),
            Item::Cached(cache_b, bounds_b, transformation_b),
        ) => {
            Arc::ptr_eq(cache_a, cache_b)
                && bounds_a == bounds_b
                && transformation_a == transformation_b
        }
        _ => false,
    }
}

fn image_bounds(image: &Image, clip: Rectangle) -> Option<Rectangle> {
    image
        .bounds()
        .expand(early(image) + 1.0)
        .intersection(&clip)
}

/// How far before its bounds a picture may start, in logical pixels: it is drawn from a whole
/// pixel of its own, and one shown larger than it is has pixels larger than the screen's.
pub fn early(image: &Image) -> f32 {
    match image {
        Image::Raster {
            image:
                core::Image {
                    handle: core::image::Handle::Rgba { width, height, .. },
                    ..
                },
            bounds,
            ..
        } => (bounds.width / (*width).max(1) as f32)
            .max(bounds.height / (*height).max(1) as f32),
        // The size is not known here: as if the picture were a single pixel.
        Image::Raster { bounds, .. } => bounds.width.max(bounds.height),
        Image::Vector { .. } => 1.0,
    }
}

impl Default for Layer {
    fn default() -> Self {
        Self {
            bounds: Rectangle::INFINITE,
            quads: Vec::new(),
            primitives: Vec::new(),
            text: Vec::new(),
            images: Vec::new(),
        }
    }
}

impl graphics::Layer for Layer {
    fn with_bounds(bounds: Rectangle) -> Self {
        Self {
            bounds,
            ..Self::default()
        }
    }

    fn bounds(&self) -> Rectangle {
        self.bounds
    }

    fn flush(&mut self) {}

    fn resize(&mut self, bounds: Rectangle) {
        self.bounds = bounds;
    }

    fn reset(&mut self) {
        self.bounds = Rectangle::INFINITE;

        self.quads.clear();
        self.primitives.clear();
        self.text.clear();
        self.images.clear();
    }

    fn start(&self) -> usize {
        if !self.quads.is_empty() {
            return 1;
        }

        if !self.primitives.is_empty() {
            return 2;
        }

        if !self.images.is_empty() {
            return 3;
        }

        if !self.text.is_empty() {
            return 4;
        }

        usize::MAX
    }

    fn end(&self) -> usize {
        if !self.text.is_empty() {
            return 4;
        }

        if !self.images.is_empty() {
            return 3;
        }

        if !self.primitives.is_empty() {
            return 2;
        }

        if !self.quads.is_empty() {
            return 1;
        }

        0
    }

    fn merge(&mut self, layer: &mut Self) {
        self.quads.append(&mut layer.quads);
        self.primitives.append(&mut layer.primitives);
        self.text.append(&mut layer.text);
        self.images.append(&mut layer.images);
    }
}

#[derive(Debug, Clone)]
pub enum Item<T> {
    Live(T),
    Group(Vec<T>, Rectangle, Transformation),
    Cached(Arc<[T]>, Rectangle, Transformation),
}

impl<T> Item<T> {
    pub fn transformation(&self) -> Transformation {
        match self {
            Item::Live(_) => Transformation::IDENTITY,
            Item::Group(_, _, transformation)
            | Item::Cached(_, _, transformation) => *transformation,
        }
    }

    pub fn clip_bounds(&self) -> Rectangle {
        match self {
            Item::Live(_) => Rectangle::INFINITE,
            Item::Group(_, clip_bounds, _)
            | Item::Cached(_, clip_bounds, _) => *clip_bounds,
        }
    }

    pub fn as_slice(&self) -> &[T] {
        match self {
            Item::Live(item) => std::slice::from_ref(item),
            Item::Group(group, _, _) => group.as_slice(),
            Item::Cached(cache, _, _) => cache,
        }
    }
}
