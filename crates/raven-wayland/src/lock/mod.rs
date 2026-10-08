//! ext-session-lock support: one managed surface per output plus the
//! per-surface configure state the app would otherwise scatter around.
//!
//! [`LockManager`] mirrors [`crate::layer::LayerManager`]: it owns the
//! ext-session-lock handle and every lock surface, resolves configure
//! sizes the same way (never zero), and tears everything down in
//! protocol-safe order on unlock.

mod manager;

pub use manager::{Configured, LockId, LockManager};
