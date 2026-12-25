//! Display rendering results on windows.
pub mod compositor;

pub use compositor::{prepare, Compositor};
pub use wgpu::Surface;
