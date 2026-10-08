//! raven-wayland — sctk glue: layer surfaces, outputs, seats, session lock.
//!
//! The app owns its state struct and the delegate macros; this crate owns the
//! details that repeat across apps: the raw-handle bridge to raven-gfx and
//! layer-surface configuration. raven-gfx never knows about wayland.

pub mod input;
pub mod layer;
pub mod lock;
pub mod output;
pub mod panel;
pub mod session_lock;
pub mod window;
use std::ptr::NonNull;

use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
};
use wayland_client::{protocol::wl_surface::WlSurface, Connection, Proxy};

/// Raw display/window handles for `wgpu`, from a live connection and surface.
/// The caller must only hand these to a surface created while `conn` and
/// `surface` are still alive (see `GfxContext::create_surface`).
pub fn raw_handles(conn: &Connection, surface: &WlSurface) -> (RawDisplayHandle, RawWindowHandle) {
    let display = WaylandDisplayHandle::new(
        NonNull::new(conn.backend().display_ptr() as *mut _).expect("live display"),
    );
    let window = WaylandWindowHandle::new(
        NonNull::new(surface.id().as_ptr() as *mut _).expect("live surface"),
    );
    (
        RawDisplayHandle::Wayland(display),
        RawWindowHandle::Wayland(window),
    )
}
