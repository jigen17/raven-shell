//! D-Bus-backed services — thin adapters over the session/system bus.
//!
//! Each module wraps one bus interface (MPRIS players,
//! org.freedesktop.Notifications, NetworkManager, BlueZ, UPower,
//! PipeWire/PulseAudio) and translates it into the same
//! publish-state/change-events shape [`crate::local`] uses, so the UI
//! never learns which side a value came from.
//!
//! Transport is zbus once each module lands; until then these are stubs.
//!
//! Contract: never import gfx or wayland; no UI types; one module per
//! interface.

pub mod audio;
pub mod bluetooth;
mod common;
pub mod mpris;
pub mod network;
pub mod notifications;
pub mod polkit;
pub mod power;
