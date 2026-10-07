//! ext-session-lock support: per-output lock-surface creation and
//! configure-size resolution for the lock screen (raven-shell/src/lock).

use smithay_client_toolkit::compositor::{CompositorState, SurfaceData};
use smithay_client_toolkit::reexports::protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1;
use smithay_client_toolkit::session_lock::{SessionLock, SessionLockSurface, SessionLockSurfaceData};
use wayland_client::protocol::{wl_output::WlOutput, wl_surface::WlSurface};
use wayland_client::{Dispatch, QueueHandle};

/// One lock surface per output — created from the `locked` handler, once
/// the compositor says the lock is actually active.
pub fn create_lock_surfaces<D>(
    lock: &SessionLock,
    compositor: &CompositorState,
    outputs: impl Iterator<Item = WlOutput>,
    qh: &QueueHandle<D>,
) -> Vec<SessionLockSurface>
where
    D: Dispatch<ext_session_lock_surface_v1::ExtSessionLockSurfaceV1, SessionLockSurfaceData>
        + Dispatch<WlSurface, SurfaceData>
        + 'static,
{
    outputs
        .map(|output| {
            let surface = compositor.create_surface(qh);
            lock.create_lock_surface(surface, &output, qh)
        })
        .collect()
}

/// A configure's `new_size` may be 0×0 ("client picks"); resolve it the
/// way layer surfaces do: own previous size, then the last known output
/// size, then a plain HD guess so the first frame never maps empty.
pub fn resolve_lock_size(
    new_size: (u32, u32),
    previous: (u32, u32),
    fallback: (u32, u32),
) -> (u32, u32) {
    let pick = |own: u32, out: u32| match own {
        0 => match out {
            0 => 1920,
            other => other,
        },
        other => other,
    };
    (
        pick(new_size.0, if previous.0 > 0 { previous.0 } else { fallback.0 }),
        pick(new_size.1, if previous.1 > 0 { previous.1 } else { fallback.1 }),
    )
}
