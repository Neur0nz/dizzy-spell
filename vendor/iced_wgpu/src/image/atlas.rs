pub mod entry;

mod allocation;
mod allocator;
mod layer;

pub use allocation::Allocation;
pub use entry::Entry;
pub use layer::Layer;

use allocator::Allocator;

/// The side of each layer of a renderer's atlas. Upstream's is 2048: 16 MiB a layer, made
/// with each window's renderer, where the app's icons and row pictures take well under one
/// MiB. At 512 a layer is 1 MiB; a picture larger than a layer is split across layers, as
/// upstream splits one larger than 2048.
pub const DEFAULT_SIZE: u32 = 512;
pub const MAX_SIZE: u32 = 2048;

use crate::core::Size;
use crate::graphics::color;

use std::sync::Arc;

#[derive(Debug)]
pub struct Atlas {
    size: Size<u32>,
    pub(super) backend: wgpu::Backend,
    /// The texture, made at the first upload: a window that never draws a picture (the hidden
    /// summon window) holds none.
    gpu: Option<Gpu>,
    pub(super) texture_layout: wgpu::BindGroupLayout,
    layers: Vec<Layer>,
}

#[derive(Debug)]
struct Gpu {
    texture: wgpu::Texture,
    #[allow(dead_code)]
    texture_view: wgpu::TextureView,
    texture_bind_group: Arc<wgpu::BindGroup>,
}

impl Atlas {
    pub fn new(
        device: &wgpu::Device,
        backend: wgpu::Backend,
        texture_layout: wgpu::BindGroupLayout,
    ) -> Self {
        Self::with_size(
            device,
            backend,
            texture_layout,
            Size::new(DEFAULT_SIZE, DEFAULT_SIZE),
        )
    }

    /// An atlas with layers of this size or, where a side of it is longer than [`MAX_SIZE`], of
    /// as few equal parts of it as are not: a picture of that size fills them (dizzy-spell
    /// patch).
    pub fn with_size(
        _device: &wgpu::Device,
        backend: wgpu::Backend,
        texture_layout: wgpu::BindGroupLayout,
        size: Size<u32>,
    ) -> Self {
        let part = |side: u32| side.div_ceil(side.div_ceil(MAX_SIZE).max(1));
        let size = Size::new(part(size.width), part(size.height));

        let layers = match backend {
            // On the GL backend we start with 2 layers, to help wgpu figure
            // out that this texture is `GL_TEXTURE_2D_ARRAY` rather than `GL_TEXTURE_2D`
            // https://github.com/gfx-rs/wgpu/blob/004e3efe84a320d9331371ed31fa50baa2414911/wgpu-hal/src/gles/mod.rs#L371
            wgpu::Backend::Gl => vec![Layer::Empty, Layer::Empty],
            _ => vec![Layer::Empty],
        };

        Atlas {
            size,
            backend,
            gpu: None,
            texture_layout,
            layers,
        }
    }

    /// A texture of `layers` layers and its bind group.
    fn make(&self, device: &wgpu::Device, layers: usize) -> Gpu {
        // On the GL backend if layers.len() is a multiple of 6 we need to help wgpu figure out that this texture
        // is still a `GL_TEXTURE_2D_ARRAY` rather than `GL_TEXTURE_CUBE_MAP` or `GL_TEXTURE_CUBE_ARRAY`.
        // This will over-allocate some unused memory on GL, but it's better than not being able to
        // grow the atlas past multiples of 6!
        // https://github.com/gfx-rs/wgpu/blob/004e3efe84a320d9331371ed31fa50baa2414911/wgpu-hal/src/gles/mod.rs#L371
        let depth_or_array_layers = match self.backend {
            wgpu::Backend::Gl if layers.is_multiple_of(6) => layers as u32 + 1,
            _ => layers as u32,
        };

        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("iced_wgpu::image texture atlas"),
            size: wgpu::Extent3d {
                width: self.size.width,
                height: self.size.height,
                depth_or_array_layers,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: if color::GAMMA_CORRECTION {
                wgpu::TextureFormat::Rgba8UnormSrgb
            } else {
                wgpu::TextureFormat::Rgba8Unorm
            },
            usage: wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });

        let texture_view = texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });

        let texture_bind_group =
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("iced_wgpu::image texture atlas bind group"),
                layout: &self.texture_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&texture_view),
                }],
            });

        Gpu {
            texture,
            texture_view,
            texture_bind_group: Arc::new(texture_bind_group),
        }
    }

    /// How many pixels its texture has room for.
    #[cfg(all(test, feature = "image"))]
    pub fn texels(&self) -> u64 {
        self.layers.len() as u64
            * u64::from(self.size.width)
            * u64::from(self.size.height)
    }

    /// The bind group of the texture. Asked only for an entry uploaded to it, so the texture
    /// exists.
    pub fn bind_group(&self) -> &Arc<wgpu::BindGroup> {
        &self
            .gpu
            .as_ref()
            .expect("an atlas with an entry has a texture")
            .texture_bind_group
    }

    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        belt: &mut wgpu::util::StagingBelt,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Option<Entry> {
        let entry = {
            let current_size = self.layers.len();
            let entry = self.allocate(width, height)?;

            // We grow the internal texture after allocating if necessary
            if self.gpu.is_none() {
                self.gpu = Some(self.make(device, self.layers.len()));
            } else {
                let new_layers = self.layers.len() - current_size;
                self.grow(new_layers, device, encoder);
            }

            entry
        };

        log::debug!("Allocated atlas entry: {entry:?}");

        match &entry {
            Entry::Contiguous(allocation) => {
                self.upload_allocation(
                    pixels, width, 0, allocation, device, encoder, belt,
                );
            }
            Entry::Fragmented { fragments, .. } => {
                for fragment in fragments {
                    let (x, y) = fragment.position;
                    let offset = 4 * (y * width + x) as usize;

                    self.upload_allocation(
                        pixels,
                        width,
                        offset,
                        &fragment.allocation,
                        device,
                        encoder,
                        belt,
                    );
                }
            }
        }

        if log::log_enabled!(log::Level::Debug) {
            log::debug!(
                "Atlas layers: {} (busy: {}, allocations: {})",
                self.layers.len(),
                self.layers.iter().filter(|layer| !layer.is_empty()).count(),
                self.layers.iter().map(Layer::allocations).sum::<usize>(),
            );
        }

        Some(entry)
    }

    /// Uploads a picture to a texture of its own, which goes with the bind group (dizzy-spell
    /// patch).
    pub fn upload_alone(
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        backend: wgpu::Backend,
        texture_layout: wgpu::BindGroupLayout,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Option<(Entry, Arc<wgpu::BindGroup>)> {
        let mut atlas = Self::with_size(
            device,
            backend,
            texture_layout,
            Size::new(width, height),
        );

        // A belt keeps what it was given for the next upload. These are large and rare, so each
        // gets its own; upstream kept as much as the largest picture ever shown.
        let mut belt = wgpu::util::StagingBelt::new(1024 * 1024);
        let entry =
            atlas.upload(device, encoder, &mut belt, width, height, pixels)?;
        belt.finish();

        Some((entry, atlas.bind_group().clone()))
    }

    pub fn remove(&mut self, entry: &Entry) {
        log::debug!("Removing atlas entry: {entry:?}");

        match entry {
            Entry::Contiguous(allocation) => {
                self.deallocate(allocation);
            }
            Entry::Fragmented { fragments, .. } => {
                for fragment in fragments {
                    self.deallocate(&fragment.allocation);
                }
            }
        }
    }

    fn allocate(&mut self, width: u32, height: u32) -> Option<Entry> {
        // Allocate one layer if texture fits perfectly
        if width == self.size.width && height == self.size.height {
            let mut empty_layers = self
                .layers
                .iter_mut()
                .enumerate()
                .filter(|(_, layer)| layer.is_empty());

            if let Some((i, layer)) = empty_layers.next() {
                *layer = Layer::Full;

                return Some(Entry::Contiguous(Allocation::Full {
                    layer: i,
                    size: self.size,
                }));
            }

            self.layers.push(Layer::Full);

            return Some(Entry::Contiguous(Allocation::Full {
                layer: self.layers.len() - 1,
                size: self.size,
            }));
        }

        // Split big textures across multiple layers
        if width > self.size.width || height > self.size.height {
            let mut fragments = Vec::new();
            let mut y = 0;

            while y < height {
                let height = std::cmp::min(height - y, self.size.height);
                let mut x = 0;

                while x < width {
                    let width = std::cmp::min(width - x, self.size.width);

                    let allocation = self.allocate(width, height)?;

                    if let Entry::Contiguous(allocation) = allocation {
                        fragments.push(entry::Fragment {
                            position: (x, y),
                            allocation,
                        });
                    }

                    x += width;
                }

                y += height;
            }

            return Some(Entry::Fragmented {
                size: Size::new(width, height),
                fragments,
            });
        }

        // Try allocating on an existing layer
        for (i, layer) in self.layers.iter_mut().enumerate() {
            match layer {
                Layer::Empty => {
                    let mut allocator = Allocator::new(self.size);

                    if let Some(region) = allocator.allocate(width, height) {
                        *layer = Layer::Busy(allocator);

                        return Some(Entry::Contiguous(Allocation::Partial {
                            region,
                            layer: i,
                            atlas_size: self.size,
                        }));
                    }
                }
                Layer::Busy(allocator) => {
                    if let Some(region) = allocator.allocate(width, height) {
                        return Some(Entry::Contiguous(Allocation::Partial {
                            region,
                            layer: i,
                            atlas_size: self.size,
                        }));
                    }
                }
                Layer::Full => {}
            }
        }

        // Create new layer with atlas allocator
        let mut allocator = Allocator::new(self.size);

        if let Some(region) = allocator.allocate(width, height) {
            self.layers.push(Layer::Busy(allocator));

            return Some(Entry::Contiguous(Allocation::Partial {
                region,
                layer: self.layers.len() - 1,
                atlas_size: self.size,
            }));
        }

        // We ran out of memory (?)
        None
    }

    fn deallocate(&mut self, allocation: &Allocation) {
        log::debug!("Deallocating atlas: {allocation:?}");

        match allocation {
            Allocation::Full { layer, .. } => {
                self.layers[*layer] = Layer::Empty;
            }
            Allocation::Partial { layer, region, .. } => {
                let layer = &mut self.layers[*layer];

                if let Layer::Busy(allocator) = layer {
                    allocator.deallocate(region);

                    if allocator.is_empty() {
                        *layer = Layer::Empty;
                    }
                }
            }
        }
    }

    fn upload_allocation(
        &self,
        pixels: &[u8],
        image_width: u32,
        offset: usize,
        allocation: &Allocation,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        belt: &mut wgpu::util::StagingBelt,
    ) {
        let (x, y) = allocation.position();
        let Size { width, height } = allocation.size();
        let layer = allocation.layer();
        let [near, far] = allocation.padding();
        let padded = Size::new(
            near.width + width + far.width,
            near.height + height + far.height,
        );

        // It is a webgpu requirement that:
        //   BufferCopyView.layout.bytes_per_row % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT == 0
        // So we calculate bytes_per_row by rounding width up to the next
        // multiple of wgpu::COPY_BYTES_PER_ROW_ALIGNMENT.
        let bytes_per_row = (4 * padded.width)
            .next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            as usize;
        let total_bytes = bytes_per_row * padded.height as usize;

        let buffer_slice = belt.allocate(
            wgpu::BufferSize::new(total_bytes as u64).unwrap(),
            wgpu::BufferSize::new(8 * 4).unwrap(),
            device,
        );

        const PIXEL: usize = 4;

        let mut fragment = buffer_slice.get_mapped_range_mut();
        let w = width as usize;
        let h = height as usize;
        let stride = PIXEL * w;

        // Copy image rows, with the padding they have at the sides. The first and the last are
        // repeated as the padding above and below.
        for row in 0..padded.height as usize {
            let of = row.saturating_sub(near.height as usize).min(h - 1);
            let src = offset + of * PIXEL * image_width as usize;
            let pixels = &pixels[src..src + stride];

            let start = row * bytes_per_row;
            let (left, rest) = fragment
                [start..start + PIXEL * padded.width as usize]
                .split_at_mut(PIXEL * near.width as usize);
            let (inside, right) = rest.split_at_mut(stride);

            inside.copy_from_slice(pixels);

            for pixel in left.chunks_exact_mut(PIXEL) {
                pixel.copy_from_slice(&pixels[..PIXEL]);
            }

            for pixel in right.chunks_exact_mut(PIXEL) {
                pixel.copy_from_slice(&pixels[stride - PIXEL..]);
            }
        }

        // Copy actual image
        encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: buffer_slice.buffer(),
                layout: wgpu::TexelCopyBufferLayout {
                    offset: buffer_slice.offset(),
                    bytes_per_row: Some(bytes_per_row as u32),
                    rows_per_image: Some(padded.height),
                },
            },
            wgpu::TexelCopyTextureInfo {
                texture: &self
                    .gpu
                    .as_ref()
                    .expect("made before an upload")
                    .texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: x - near.width,
                    y: y - near.height,
                    z: layer as u32,
                },
                aspect: wgpu::TextureAspect::default(),
            },
            wgpu::Extent3d {
                width: padded.width,
                height: padded.height,
                depth_or_array_layers: 1,
            },
        );
    }

    fn grow(
        &mut self,
        amount: usize,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
    ) {
        if amount == 0 {
            return;
        }

        let new = self.make(device, self.layers.len());
        let old = self.gpu.as_ref().expect("grown only once made");

        let amount_to_copy = self.layers.len() - amount;

        for (i, layer) in self.layers.iter().take(amount_to_copy).enumerate() {
            if layer.is_empty() {
                continue;
            }

            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &old.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: i as u32,
                    },
                    aspect: wgpu::TextureAspect::default(),
                },
                wgpu::TexelCopyTextureInfo {
                    texture: &new.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: i as u32,
                    },
                    aspect: wgpu::TextureAspect::default(),
                },
                wgpu::Extent3d {
                    width: self.size.width,
                    height: self.size.height,
                    depth_or_array_layers: 1,
                },
            );
        }

        self.gpu = Some(new);
    }
}
