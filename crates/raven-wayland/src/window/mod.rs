//! Floating xdg-shell windows: the same ownership shape as
//! [`crate::layer`] and [`crate::lock`] — a manager owns the role
//! objects (here sctk `Window`s via `XdgShell`) and their
//! per-surface state, the app never repeats creation boilerplate.
//!
//! Nothing in the shell creates floating windows yet, but when it does
//! (e.g. a detached media card or debug inspector), it goes through this
//! one struct instead of scattering `XdgShell::create_window` calls.

mod manager;
mod opts;

pub use manager::{Configured, WindowId, WindowManager};
pub use opts::WindowOpts;
