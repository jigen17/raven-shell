//! Shared plumbing for the dbus services. One thread per service,
//! async-io driven, callbacks deliver state. Centralised here so every
//! module has exactly the same shape:
//!
//! ```text
//! spawn(on_event) -> JoinHandle
//!     std::thread + async_io::block_on
//!     wait for daemon -> initial snapshot -> react to signals
//! ```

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

/// Run `fut` on its own named thread via `async_io::block_on`. This is
/// the one spawn site every watcher uses; no service brings its own
/// executor.
pub(crate) fn spawn_thread<F, Fut>(
    name: &'static str,
    start: F,
) -> std::io::Result<std::thread::JoinHandle<()>>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()>,
{
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || async_io::block_on(start()))
}
