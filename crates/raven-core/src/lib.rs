//! raven-core — boring, dependency-light foundation shared by every other crate.
//!
//! No wayland, no wgpu, no zbus, no cosmic-text. If a type is needed by two
//! crates and knows nothing about rendering or protocols, it belongs here.

pub mod anim;
pub mod color;
pub mod error;
pub mod geometry;
pub mod locale;
pub mod log;
pub mod palette;
pub mod xdg;
