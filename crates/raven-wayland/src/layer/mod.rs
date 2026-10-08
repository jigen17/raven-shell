//! Layer-surface configuration and lifetime management, shared by the
//! wallpaper daemon and the shell's panels.
//!
//! - [`names`]   config-string enums + conversions to/from sctk types
//! - [`opts`]    [`LayerOpts`]: what a surface should look like (+ presets)
//! - [`spec`]    the serde shape of [`LayerOpts`] (private plumbing)
//! - [`manager`] [`LayerManager`]: owns live surfaces and their state
//!
//! A `[bar]`-style TOML table deserializes straight into [`LayerOpts`];
//! the app hands that to [`LayerManager::create`].

mod manager;
mod names;
mod opts;
mod spec;

pub use manager::{resolve_size, Configured, LayerId, LayerManager};
pub use names::{Edge, KeyboardName, LayerName};
pub use opts::LayerOpts;
