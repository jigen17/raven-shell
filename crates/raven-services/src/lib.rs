//! raven-services — state + change events, one module per integration.
//!
//! Never imports gfx or wayland. Services publish state; UI subscribes.
pub mod wallpaper;

pub mod notifications;
pub mod mpris;
pub mod network;
pub mod bluetooth;
pub mod power;
pub mod audio;
pub mod compositor;

pub use wallpaper::{ResolvedAnimation, WallpaperConfig, WallpaperService};
