//! [`WindowManager`]: owns every floating xdg window plus the
//! per-window state the app would otherwise scatter around.

use smithay_client_toolkit::compositor::{CompositorState, SurfaceData};
use smithay_client_toolkit::reexports::protocols::xdg::shell::client::{
    xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel,
};
use smithay_client_toolkit::shell::xdg::window::{Window, WindowConfigure, WindowHandler};
use smithay_client_toolkit::reexports::protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1;
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Dispatch, Proxy, QueueHandle};

use crate::layer::resolve_size;
use super::opts::WindowOpts;

/// Stable handle to a managed window; survives other windows closing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowId(u32);

/// Result of a processed configure event.
#[derive(Debug, Clone, Copy)]
pub struct Configured {
    pub id: WindowId,
    /// Resolved, never-zero size to render at.
    pub size: (u32, u32),
    /// True for the first configure: safe to start drawing now.
    pub first: bool,
    /// Compositor-fed state (no separate event channel needed).
    pub maximized: bool,
    pub fullscreen: bool,
    pub resizing: bool,
    pub activated: bool,
}

struct ManagedWindow {
    id: WindowId,
    window: Window,
    size: (u32, u32),
    configured: bool,
}

/// Owns the floating-window inventory. Configure events are fed in
/// from the app's `WindowHandler` implementation, like `LayerManager`
/// does for layer surfaces.
pub struct WindowManager {
    shell: XdgShell,
    windows: Vec<ManagedWindow>,
    next_id: u32,
}

impl WindowManager {
    pub fn new(shell: XdgShell) -> Self {
        Self {
            shell,
            windows: Vec::new(),
            next_id: 0,
        }
    }

    /// Create an unmapped window; commit to map it (the manager commits).
    pub fn create<D>(
        &mut self,
        compositor: &CompositorState,
        opts: WindowOpts,
        qh: &QueueHandle<D>,
    ) -> WindowId
    where
        D: Dispatch<WlSurface, SurfaceData>
            + Dispatch<XdgSurface, smithay_client_toolkit::shell::xdg::window::WindowData>
            + Dispatch<XdgToplevel, smithay_client_toolkit::shell::xdg::window::WindowData>
            + Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, smithay_client_toolkit::shell::xdg::window::WindowData>
            + WindowHandler
            + 'static,
    {
        let surface = compositor.create_surface(qh);
        let window = self.shell.create_window(
            surface,
            opts.decorations,
            qh,
        );

        window.set_title(&opts.title);
        window.set_app_id(&opts.app_id);
        if opts.size != (0, 0) {
            // size is hinted through min/max — xdg windows size themselves;
            let _ = &opts.size;
        }
        if let Some((w, h)) = opts.min_size {
            window.set_min_size(Some((w, h)));
        }
        if let Some((w, h)) = opts.max_size {
            window.set_max_size(Some((w, h)));
        }
        if opts.maximized {
            window.set_maximized();
        }
        if opts.fullscreen {
            window.set_fullscreen(None);
        }

        window.commit();

        let id = WindowId(self.next_id);
        self.next_id += 1;
        self.windows.push(ManagedWindow {
            id,
            window,
            size: (0, 0),
            configured: false,
        });
        id
    }

    /// Feed a configure event (from the app's `WindowHandler::configure`).
    /// `configure.new_size` axes may be unspecified; `suggested_bounds`
    /// or the previous size fill in — never zero.
    pub fn configure(&mut self, window: &Window, cfg: &WindowConfigure) -> Option<Configured> {
        let entry = self
            .windows
            .iter_mut()
            .find(|w| w.window.xdg_toplevel().id() == window.xdg_toplevel().id())?;

        let new_size = (
            cfg.new_size.0.map_or(0, |v| v.get()),
            cfg.new_size.1.map_or(0, |v| v.get()),
        );
        let fallback = cfg.suggested_bounds.unwrap_or(entry.size);
        entry.size = resolve_size(new_size, entry.size, fallback);
        let first = !entry.configured;
        entry.configured = true;

        Some(Configured {
            id: entry.id,
            size: entry.size,
            first,
            maximized: cfg.is_maximized(),
            fullscreen: cfg.is_fullscreen(),
            resizing: cfg.is_resizing(),
            activated: cfg.is_activated(),
        })
    }

    pub fn id_of(&self, window: &Window) -> Option<WindowId> {
        self.windows
            .iter()
            .find(|w| w.window.xdg_toplevel().id() == window.xdg_toplevel().id())
            .map(|w| w.id)
    }

    pub fn window(&self, id: WindowId) -> Option<&Window> {
        self.get(id).map(|w| &w.window)
    }

    pub fn size(&self, id: WindowId) -> Option<(u32, u32)> {
        self.get(id).map(|w| w.size)
    }

    pub fn is_configured(&self, id: WindowId) -> bool {
        self.get(id).is_some_and(|w| w.configured)
    }

    /// Drop a window; dropping all [`Window`] handles destroys it.
    pub fn remove(&mut self, id: WindowId) -> bool {
        let before = self.windows.len();
        self.windows.retain(|w| w.id != id);
        self.windows.len() != before
    }

    pub fn len(&self) -> usize {
        self.windows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    fn get(&self, id: WindowId) -> Option<&ManagedWindow> {
        self.windows.iter().find(|w| w.id == id)
    }
}
