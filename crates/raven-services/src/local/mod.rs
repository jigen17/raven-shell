//! In-process services — no D-Bus anywhere in this directory.
//!
//! The shell owns these end to end: wallpaper config lives on disk, change
//! events come from the shell's own scheduler or a peer compositor's
//! socket. Deterministic and testable without a session bus.
//!
//! Contract: never import gfx or wayland; publish state, let the UI
//! subscribe.

pub mod clock;
pub mod compositor;
pub mod sysinfo;
pub mod wallpaper;

pub use clock::{Clock, ClockState};
pub use sysinfo::{SysInfo, SysInfoService};
pub use wallpaper::{ResolvedAnimation, WallpaperConfig, WallpaperService};
