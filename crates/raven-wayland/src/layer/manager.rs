//! [`LayerManager`]: owns live layer surfaces plus the per-surface state
//! the app would otherwise scatter around its main struct.

use smithay_client_toolkit::compositor::{CompositorState, SurfaceData};
use smithay_client_toolkit::shell::wlr_layer::{LayerShell, LayerSurface, LayerSurfaceData};
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::protocol::{wl_output::WlOutput, wl_surface::WlSurface};
use wayland_client::{Dispatch, QueueHandle};
use smithay_client_toolkit::reexports::protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::ZwlrLayerSurfaceV1;

use super::opts::LayerOpts;

/// Stable handle to a managed layer; survives other layers being removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LayerId(u32);

/// Result of a processed configure event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Configured {
    pub id: LayerId,
    /// Resolved, never-zero size to render at.
    pub size: (u32, u32),
    /// True for the first configure: safe to start drawing now.
    pub first: bool,
}

struct ManagedLayer {
    id: LayerId,
    surface: LayerSurface,
    opts: LayerOpts,
    output: Option<WlOutput>,
    size: (u32, u32),
    configured: bool,
}

#[derive(Default)]
pub struct LayerManager {
    layers: Vec<ManagedLayer>,
    next_id: u32,
}

impl LayerManager {
    pub fn new() -> Self {
        Self::default()
    }

    // ---- lifecycle -------------------------------------------------------

    /// Create, configure and do the initial commit for a new layer surface.
    /// `output = None` lets the compositor choose.
    pub fn create<D>(
        &mut self,
        shell: &LayerShell,
        compositor: &CompositorState,
        qh: &QueueHandle<D>,
        opts: LayerOpts,
        output: Option<WlOutput>,
    ) -> LayerId
    where
        D: Dispatch<WlSurface, SurfaceData>
            + Dispatch<ZwlrLayerSurfaceV1, LayerSurfaceData>
            + 'static,
    {
        let wl_surface = compositor.create_surface(qh);
        let surface = shell.create_layer_surface(
            qh,
            wl_surface,
            opts.layer,
            Some(opts.namespace.clone()),
            output.as_ref(),
        );
        opts.apply(&surface);
        surface.commit(); // empty commit triggers the first configure

        let id = LayerId(self.next_id);
        self.next_id += 1;
        self.layers.push(ManagedLayer {
            id,
            surface,
            opts,
            output,
            size: (0, 0),
            configured: false,
        });
        id
    }

    /// Re-map a layer that was unmapped (null buffer attached): re-apply
    /// the stored opts and commit without a buffer. The compositor will
    /// send a fresh configure, after which the client may attach a buffer
    /// again. Without this the surface stays unmapped forever.
    pub fn remap(&mut self, id: LayerId) {
        if let Some(l) = self.get_mut(id) {
            l.opts.apply(&l.surface);
            l.surface.commit();
            l.configured = false;
            l.size = (0, 0);
        }
    }

    /// Re-apply new options to a live layer (config hot-reload).
    /// The namespace is fixed at creation and is not changed.
    pub fn reapply(&mut self, id: LayerId, opts: LayerOpts) {
        if let Some(l) = self.get_mut(id) {
            if l.opts.layer != opts.layer {
                l.surface.set_layer(opts.layer);
            }
            opts.apply(&l.surface);
            l.surface.commit();
            l.opts = LayerOpts { namespace: l.opts.namespace.clone(), ..opts };
        }
    }

    /// Drop a layer; dropping the `LayerSurface` destroys it.
    pub fn remove(&mut self, id: LayerId) -> bool {
        let before = self.layers.len();
        self.layers.retain(|l| l.id != id);
        self.layers.len() != before
    }

    /// Drop every layer bound to `output` (call when an output goes away).
    pub fn remove_for_output(&mut self, output: &WlOutput) {
        self.layers.retain(|l| l.output.as_ref() != Some(output));
    }

    // ---- events ----------------------------------------------------------

    /// Handle a `configure` for `surface`. `fallback` is the last known
    /// output size. Returns `None` if the surface isn't ours.
    pub fn configure(
        &mut self,
        surface: &LayerSurface,
        new_size: (u32, u32),
        fallback: (u32, u32),
    ) -> Option<Configured> {
        let l = self
            .layers
            .iter_mut()
            .find(|l| l.surface.wl_surface() == surface.wl_surface())?;
        l.size = resolve_size(new_size, l.size, fallback);
        let first = !l.configured;
        l.configured = true;
        Some(Configured { id: l.id, size: l.size, first })
    }

    // ---- lookups ---------------------------------------------------------

    pub fn id_of(&self, surface: &LayerSurface) -> Option<LayerId> {
        self.layers
            .iter()
            .find(|l| l.surface.wl_surface() == surface.wl_surface())
            .map(|l| l.id)
    }

    pub fn surface(&self, id: LayerId) -> Option<&LayerSurface> {
        self.get(id).map(|l| &l.surface)
    }

    pub fn opts(&self, id: LayerId) -> Option<&LayerOpts> {
        self.get(id).map(|l| &l.opts)
    }

    pub fn size(&self, id: LayerId) -> Option<(u32, u32)> {
        self.get(id).map(|l| l.size)
    }

    pub fn is_configured(&self, id: LayerId) -> bool {
        self.get(id).is_some_and(|l| l.configured)
    }

    pub fn len(&self) -> usize {
        self.layers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    fn get(&self, id: LayerId) -> Option<&ManagedLayer> {
        self.layers.iter().find(|l| l.id == id)
    }

    fn get_mut(&mut self, id: LayerId) -> Option<&mut ManagedLayer> {
        self.layers.iter_mut().find(|l| l.id == id)
    }
}

/// A configure's `new_size` may be 0 per axis ("client picks"). Resolve
/// each axis independently: new size, then previous, then the output
/// fallback, then a default (1920 wide / 1080 tall) so a frame never maps
/// empty. The lock-screen code can reuse this too.
pub fn resolve_size(new: (u32, u32), previous: (u32, u32), fallback: (u32, u32)) -> (u32, u32) {
    fn axis(new: u32, prev: u32, fb: u32, default: u32) -> u32 {
        [new, prev, fb].into_iter().find(|&v| v > 0).unwrap_or(default)
    }
    (
        axis(new.0, previous.0, fallback.0, 1920),
        axis(new.1, previous.1, fallback.1, 1080),
    )
}

#[cfg(test)]
mod tests {
    use super::resolve_size;

    #[test]
    fn own_size_wins() {
        assert_eq!(resolve_size((800, 600), (1, 1), (2, 2)), (800, 600));
    }

    #[test]
    fn falls_back_per_axis() {
        assert_eq!(resolve_size((0, 30), (1280, 0), (1920, 1080)), (1280, 30));
        assert_eq!(resolve_size((0, 0), (0, 0), (2560, 1440)), (2560, 1440));
    }

    #[test]
    fn last_resort_is_hd_not_square() {
        assert_eq!(resolve_size((0, 0), (0, 0), (0, 0)), (1920, 1080));
    }
}
