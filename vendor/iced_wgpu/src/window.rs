//! Display rendering results on windows.
pub mod compositor;
mod surface;

pub use compositor::{prepare, Compositor};
pub use surface::Surface;
