//! [`LockManager`]: owns the session lock and every per-output lock
//! surface, with the same id/size/configured shape as `LayerManager`.

use smithay_client_toolkit::compositor::{CompositorState, SurfaceData};
use smithay_client_toolkit::reexports::protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1;
use smithay_client_toolkit::session_lock::{SessionLock, SessionLockSurface, SessionLockSurfaceData};
use wayland_client::protocol::{wl_output::WlOutput, wl_surface::WlSurface};
use wayland_client::{Dispatch, QueueHandle};

use crate::layer::resolve_size;

/// Stable handle to a managed lock surface; survives other drops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LockId(u32);

/// Result of a processed configure event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Configured {
    pub id: LockId,
    /// Resolved, never-zero size to render at.
    pub size: (u32, u32),
    /// True for the first configure: safe to start drawing now.
    pub first: bool,
}

struct ManagedLock {
    id: LockId,
    surface: SessionLockSurface,
    output: Option<WlOutput>,
    size: (u32, u32),
    configured: bool,
}

/// Owns the ext-session-lock handle and every per-output surface. The
/// lock handle is consumed on [`LockManager::unlock`]; entries are
/// dropped first — destroying the surfaces before the lock releases
/// avoids a protocol failure that would leave the session locked.
pub struct LockManager {
    lock: Option<SessionLock>,
    entries: Vec<ManagedLock>,
    next_id: u32,
}

impl LockManager {
    pub fn new(lock: SessionLock) -> Self {
        Self {
            lock: Some(lock),
            entries: Vec::new(),
            next_id: 0,
        }
    }

    /// Create one lock surface per output.
    pub fn create_surfaces<D>(
        &mut self,
        compositor: &CompositorState,
        outputs: impl Iterator<Item = WlOutput>,
        qh: &QueueHandle<D>,
    ) -> Vec<LockId>
    where
        D: Dispatch<ext_session_lock_surface_v1::ExtSessionLockSurfaceV1, SessionLockSurfaceData>
            + Dispatch<WlSurface, SurfaceData>
            + 'static,
    {
        let Some(lock) = self.lock.as_ref() else {
            return Vec::new();
        };
        outputs
            .map(|output| {
                let surface = compositor.create_surface(qh);
                let surface = lock.create_lock_surface(surface, &output, qh);
                let id = LockId(self.next_id);
                self.next_id += 1;
                self.entries.push(ManagedLock {
                    id,
                    surface,
                    output: Some(output),
                    size: (0, 0),
                    configured: false,
                });
                id
            })
            .collect()
    }

    /// Handle a configure for `surface` (matches by underlying `WlSurface`).
    /// `fallback` is the last known output size. Returns `None` when the
    /// surface isn't ours. Uses [`resolve_size`] so a 0 axis never
    /// yields an empty buffer.
    pub fn configure(
        &mut self,
        surface: &WlSurface,
        new_size: (u32, u32),
        fallback: (u32, u32),
    ) -> Option<Configured> {
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.surface.wl_surface() == surface)?;
        entry.size = resolve_size(new_size, entry.size, fallback);
        let first = !entry.configured;
        entry.configured = true;
        Some(Configured {
            id: entry.id,
            size: entry.size,
            first,
        })
    }

    pub fn id_of(&self, surface: &WlSurface) -> Option<LockId> {
        self.entries
            .iter()
            .find(|e| e.surface.wl_surface() == surface)
            .map(|e| e.id)
    }

    pub fn surface(&self, id: LockId) -> Option<&SessionLockSurface> {
        self.get(id).map(|e| &e.surface)
    }

    pub fn size(&self, id: LockId) -> Option<(u32, u32)> {
        self.get(id).map(|e| e.size)
    }

    pub fn output(&self, id: LockId) -> Option<&WlOutput> {
        self.get(id).and_then(|e| e.output.as_ref())
    }

    pub fn is_configured(&self, id: LockId) -> bool {
        self.get(id).is_some_and(|e| e.configured)
    }

    /// Every managed entry as `(id, size, configured)` — for drawing all.
    pub fn entries(&self) -> impl Iterator<Item = (LockId, &SessionLockSurface, (u32, u32), bool)> {
        self.entries
            .iter()
            .map(|e| (e.id, &e.surface, e.size, e.configured))
    }

    /// Drop all surfaces, then release the lock handle. Surfaces must go
    /// before `unlock` — this preserves the previous fail-secure order.
    pub fn unlock(mut self) {
        self.entries.clear();
        if let Some(lock) = self.lock.take() {
            lock.unlock();
        }
    }

    fn get(&self, id: LockId) -> Option<&ManagedLock> {
        self.entries.iter().find(|e| e.id == id)
    }
}
