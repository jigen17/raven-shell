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
pub mod brightness;
pub mod mpris;
pub mod network;
pub mod notifications;
pub mod polkit;
pub mod power;
use std::time::Duration;

/// Every bus read is capped at this: a hung player or device may stall its
/// own card for half a second, never the watcher thread (the zbus default
/// is 25s — a busy Firefox would freeze the media card for that long).
pub(crate) const READ_TIMEOUT: Duration = Duration::from_millis(500);

/// Race `fut` against [`READ_TIMEOUT`]. A timeout is an `Err`, so callers
/// keep their last known state — slow must never look like "gone".
pub(crate) async fn timed<T>(
    label: String,
    fut: impl std::future::Future<Output = T>,
) -> Result<T, String> {
    match futures_util::future::select(Box::pin(fut), async_io::Timer::after(READ_TIMEOUT)).await {
        futures_util::future::Either::Left((value, _)) => Ok(value),
        futures_util::future::Either::Right(_) => {
            Err(format!("{label}: timed out after {READ_TIMEOUT:?}"))
        }
    }
}

/// True when the error only means the name or interface is gone — the
/// peer left the bus or never had what we asked for (skip it). Timeouts
/// and disconnects are NOT this: they must keep the last state instead
/// of clearing the card.
pub(crate) fn vanished(e: &zbus::fdo::Error) -> bool {
    matches!(
        e,
        zbus::fdo::Error::ServiceUnknown(_)
            | zbus::fdo::Error::NameHasNoOwner(_)
            | zbus::fdo::Error::UnknownMethod(_)
            | zbus::fdo::Error::UnknownObject(_)
            | zbus::fdo::Error::UnknownInterface(_)
            | zbus::fdo::Error::UnknownProperty(_)
    )
}
