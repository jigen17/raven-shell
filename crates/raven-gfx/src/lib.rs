//! raven-gfx — wgpu renderer, no wayland knowledge.
//!
//! Surfaces are created from raw window handles supplied by the caller;
//! this crate never imports wayland-client.

pub mod context;
pub mod image;
pub mod rect;
pub mod renderer;
pub mod text;
pub mod ui;

pub use context::{GfxContext, GfxError};
pub use image::{upload_rgba, upload_rgba_pair, upload_solid};
pub use renderer::{Renderer, configure_surface, pick_present_mode};
pub use ui::{DrawCmd, DrawList, QuadInstance, RectInstance, Shadow, TextureId, UiRenderer};
