//! Wallpaper background: a fullscreen `Layer::Background` surface with the
//! wgpu transition renderer, living inside the shell process. The shell's
//! wayland handlers drive configure/frame; `wall *` commands call in directly.

use std::path::PathBuf;
use std::sync::Arc;

use raven_gfx::{GfxContext, Renderer};
use raven_ipc::Response;
use raven_services::{ResolvedAnimation, WallpaperService};
use raven_wayland::panel::LayerOpts;

use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::shell::wlr_layer::{Layer, LayerShell, LayerSurface};
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, QueueHandle};

use crate::Shell;

pub struct Wallpaper {
    layer: LayerSurface,
    qh: QueueHandle<Shell>,
    width: u32,
    height: u32,
    configured: bool,
    frame_pending: bool,
    renderer: Option<Renderer>,
    current: Option<PathBuf>,
    /// `wall set` that arrived before the first configure (GPU not ready yet).
    pending_apply: Option<(PathBuf, Option<u32>, Option<[f32; 2]>)>,
}

impl Wallpaper {
    pub fn create(
        compositor: &CompositorState,
        layer_shell: &LayerShell,
        qh: &QueueHandle<Shell>,
    ) -> Self {
        let surface = compositor.create_surface(qh);
        let opts = LayerOpts::fullscreen(Layer::Background, "raven-wallpaper");
        let layer =
            layer_shell.create_layer_surface(qh, surface, opts.layer, Some(opts.namespace), None);
        opts.apply(&layer);
        layer.commit();
        Self {
            layer,
            qh: qh.clone(),
            width: 0,
            height: 0,
            configured: false,
            frame_pending: false,
            renderer: None,
            current: None,
            pending_apply: None,
        }
    }

    pub fn wl_surface(&self) -> &WlSurface {
        self.layer.wl_surface()
    }

    /// Layer-shell configure: the first one brings up the GPU, later ones
    /// resize the renderer.
    pub fn configure(
        &mut self,
        conn: &Connection,
        width: u32,
        height: u32,
        service: &mut WallpaperService,
    ) {
        let (w, h) = if width == 0 || height == 0 {
            (self.width.max(1920), self.height.max(1080))
        } else {
            (width, height)
        };
        self.width = w;
        self.height = h;

        if !self.configured {
            self.configured = true;
            self.init_gpu(conn, service);
            if self.renderer.is_some() {
                self.draw();
            }
        } else if let Some(renderer) = self.renderer.as_mut() {
            renderer.resize(w, h);
            self.draw();
        }
    }

    /// Compositor asks for the next frame. Returns true when the process
    /// should exit (GPU out of memory).
    pub fn on_frame(&mut self) -> bool {
        self.frame_pending = false;
        self.draw()
    }

    /// One frame: advance the transition, draw, schedule the next only while
    /// animating — idle costs nothing.
    fn draw(&mut self) -> bool {
        let Some(renderer) = self.renderer.as_mut() else {
            return false;
        };
        let animating = renderer.step();
        match renderer.draw_frame() {
            Ok(()) => {}
            Err(wgpu::SurfaceError::Lost) | Err(wgpu::SurfaceError::Outdated) => {
                let (w, h) = renderer.size;
                renderer.resize(w, h);
            }
            Err(wgpu::SurfaceError::OutOfMemory) => {
                log::error!("gpu out of memory, exiting");
                return true;
            }
            Err(_) => {}
        }
        if animating {
            self.request_redraw();
        }
        false
    }

    fn request_redraw(&mut self) {
        if !self.frame_pending {
            self.frame_pending = true;
            let surface = self.layer.wl_surface().clone();
            self.layer.wl_surface().frame(&self.qh, surface);
            self.layer.commit();
        }
    }

    /// Bring up the GPU now that we know the surface size.
    fn init_gpu(&mut self, conn: &Connection, service: &mut WallpaperService) {
        let instance = GfxContext::new_instance();
        let (display, window) = raven_wayland::raw_handles(conn, self.layer.wl_surface());
        let surface = match unsafe { GfxContext::create_surface(&instance, display, window) } {
            Ok(s) => s,
            Err(e) => {
                log::error!("wallpaper surface: {e}");
                return;
            }
        };
        let ctx = match GfxContext::init(instance, &surface, wgpu::PowerPreference::HighPerformance)
        {
            Ok(ctx) => ctx,
            Err(e) => {
                log::error!("gpu init: {e}");
                return;
            }
        };

        // A pending command wins over whatever the config remembers.
        let (path, mode, origin) = match self.pending_apply.take() {
            Some(p) => p,
            None => (service.config().wallpaper.clone(), None, None),
        };
        let first = self.first_image(&path, service);
        let initial = first.as_ref().map(|(_, img)| img);

        let renderer = match Renderer::new(
            Arc::clone(&ctx),
            surface,
            (self.width, self.height),
            initial,
        ) {
            Ok(r) => r,
            Err(e) => {
                log::error!("renderer: {e}");
                return;
            }
        };
        if let Some((used, _)) = first {
            if let Err(e) = service.set_current(used.clone()) {
                log::warn!("save config: {e}");
            }
            self.current = Some(used);
        }
        // The renderer starts static on `initial`; `mode`/`origin` only shape
        // the *next* transition, so a pre-configure `wall set` lands as the
        // starting image.
        let _ = (mode, origin);
        self.renderer = Some(renderer);
    }

    /// Decode `path`, else the first wallpaper in the provider directory.
    fn first_image(
        &self,
        path: &PathBuf,
        service: &WallpaperService,
    ) -> Option<(PathBuf, raven_decode::DecodedImage)> {
        if !path.as_os_str().is_empty() {
            if let Ok(img) = raven_decode::decode_path(path) {
                return Some((path.clone(), img));
            }
            log::warn!("couldn't decode {path:?}, falling back to first wallpaper");
        }
        let item = service.provider().list().into_iter().next()?;
        let img = raven_decode::decode_path(&item.path).ok()?;
        Some((item.path, img))
    }

    /// Apply a wallpaper: decode, transition, persist.
    pub fn apply(
        &mut self,
        service: &mut WallpaperService,
        path: PathBuf,
        mode: Option<u32>,
        origin: Option<[f32; 2]>,
    ) -> Response {
        if self.renderer.is_none() {
            self.pending_apply = Some((path, mode, origin));
            return Response::Ok;
        }
        let img = match raven_decode::decode_path(&path) {
            Ok(img) => img,
            Err(e) => return Response::Err(format!("decode {e}")),
        };
        let renderer = self.renderer.as_mut().expect("checked above");
        // Explicit CLI mode wins; otherwise the configured style decides.
        let resolved = service.config().animation.resolve(mode);
        let result = match resolved {
            ResolvedAnimation::Instant => renderer.set_wallpaper_instant(&img),
            ResolvedAnimation::Effect(m) => renderer.set_wallpaper(&img, Some(m), origin),
        };
        if let Err(e) = result {
            return Response::Err(e.to_string());
        }
        if let Err(e) = service.set_current(path.clone()) {
            log::warn!("save config: {e}");
        }
        self.current = Some(path);
        self.request_redraw();
        Response::Ok
    }

    pub fn next(&mut self, service: &mut WallpaperService) -> Response {
        if let Some(next) = service.next_interval() {
            return self.apply(service, next, None, None);
        }
        // No interval scheduler configured: plain round-robin over the folder.
        let items = service.provider().list();
        if items.is_empty() {
            return Response::Err("no wallpapers available".into());
        }
        let idx = self
            .current
            .as_ref()
            .and_then(|c| items.iter().position(|i| &i.path == c))
            .map(|i| (i + 1) % items.len())
            .unwrap_or(0);
        let path = items[idx].path.clone();
        self.apply(service, path, None, None)
    }

    pub fn status(&self) -> Response {
        Response::OkMsg(
            self.current
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "none".into()),
        )
    }
}
