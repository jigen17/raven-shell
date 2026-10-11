//! raven-services — state + change events for the shell's service layer.
//!
//! The split is structural: two directories, two contracts.
//!
//! * [`local`] — services the shell owns outright: wallpaper scheduling,
//!   compositor socket IPC. Runs in-process, config on disk, no bus.
//! * [`dbus`] — services that live on the system bus: MPRIS players,
//!   notifications, network, bluetooth, power, audio. Adapters over zbus.
//!
//! Both sides publish state and change events in the same shape and never
//! import gfx or wayland, so the UI subscribes identically either way.

pub mod auth;
pub mod dbus;
pub mod desktopentry;
pub mod local;
pub use local::{
    Clock, ClockState, ResolvedAnimation, SysInfo, SysInfoService, WallpaperConfig, WallpaperService,
};
