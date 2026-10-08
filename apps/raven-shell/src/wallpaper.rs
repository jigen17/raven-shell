//! Wallpaper background: a fullscreen `Layer::Background` surface with the
//! wgpu transition renderer, living inside the shell process. The shell's
//! wayland handlers drive configure/frame; decoding happens on worker threads
//! ([`crate::jobs`]) and lands here through [`Wallpaper::apply_decoded`].

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use raven_decode::DecodedImage;
use raven_gfx::{GfxContext, Renderer};
use raven_ipc::Response;
use raven_services::{ResolvedAnimation, WallpaperService};
use smithay_client_toolkit::shell::wlr_layer::LayerSurface;
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, QueueHandle};

use crate::Shell;

pub struct Wallpaper {
    layer: LayerSurface,
    pub layer_id: raven_wayland::layer::LayerId,
    qh: QueueHandle<Shell>,
    width: u32,
    height: u32,
    configured: bool,
    frame_pending: bool,
    renderer: Option<Renderer>,
    current: Option<PathBuf>,
    /// A downscaled copy of the current wallpaper, kept CPU-side for the
    /// session lock: the lock surface has no access to this surface's GPU
    /// textures, and must paint its own blurred backdrop from pixels.
    backdrop_seed: Option<Arc<DecodedImage>>,
    /// A decoded wallpaper that arrived before the first configure.
    pending_decoded: Option<(PathBuf, DecodedImage)>,
    /// When the outstanding frame callback was requested (starvation clock).
    requested_at: Instant,
    draw_errs: u8,
}

impl Wallpaper {
    pub fn create(
        layer: LayerSurface,
        layer_id: raven_wayland::layer::LayerId,
        qh: QueueHandle<Shell>,
    ) -> Self {
        Self {
            layer,
            layer_id,
            qh,
            width: 0,
            height: 0,
            configured: false,
            frame_pending: false,
            renderer: None,
            current: None,
            backdrop_seed: None,
            pending_decoded: None,
            requested_at: Instant::now(),
            draw_errs: 0,
        }
    }

    pub fn wl_surface(&self) -> &WlSurface {
        self.layer.wl_surface()
    }

    /// Layer-shell configure: the first one brings up the GPU (no decoding —
    /// the startup wallpaper goes through a worker job). Returns the initial
    /// path to submit when there is no already-decoded seed.
    pub fn configure(
        &mut self,
        conn: &Connection,
        width: u32,
        height: u32,
        fallback: (u32, u32),
        service: &mut WallpaperService,
    ) -> Option<PathBuf> {
        let (fw, fh) = if fallback.0 > 0 && fallback.1 > 0 {
            fallback
        } else {
            (1920, 1080)
        };
        let (w, h) = if width == 0 || height == 0 {
            if self.width > 0 && self.height > 0 {
                (self.width, self.height)
            } else {
                (fw, fh)
            }
        } else {
            (width, height)
        };
        self.width = w;
        self.height = h;

        if !self.configured {
            self.configured = true;
            let seed = self.pending_decoded.take();
            let initial = seed.as_ref().map(|(_, img)| img);
            if !self.init_gpu(conn, initial) {
                if let Some(seed) = seed {
                    self.pending_decoded = Some(seed);
                }
                return None;
            }
            let next = if let Some((path, _)) = seed {
                if let Err(e) = service.set_current(path.clone()) {
                    log::warn!("save config: {e}");
                }
                self.current = Some(path);
                None
            } else {
                self.initial_path(service)
            };
            // Bootstrap present: a fresh swapchain's first acquire cannot
            // block, and without a buffer the surface never maps — frame
            // callbacks would never arrive.
            let _ = self.draw();
            next
        } else if let Some(renderer) = self.renderer.as_mut() {
            renderer.resize(w, h);
            let _ = self.draw();
            None
        } else {
            None
        }
    }

    /// Compositor asks for the next frame — the only place we may acquire a
    /// swapchain image. Returns true when the process should exit (GPU out of
    /// memory).
    pub fn on_frame(&mut self) -> bool {
        self.frame_pending = false;
        self.draw()
    }

    /// Per-tick housekeeping. Never draws: `get_current_texture` blocks until
    /// the compositor releases a buffer, and calling it outside frame
    /// pacing (occluded surfaces withhold callbacks) wedges the whole event
    /// loop — IPC goes silent and everything reads EAGAIN. Instead, request
    /// frames while a transition runs, and settle animations whose callbacks
    /// starve for 2 s so state stays consistent without a draw.
    pub fn tick(&mut self) {
        let animating = self.renderer.as_ref().is_some_and(|r| r.is_animating());
        if !animating {
            return;
        }
        if self.frame_pending {
            if self.requested_at.elapsed() > Duration::from_secs(2) {
                log::warn!("wallpaper frame callbacks starved, settling transition");
                if let Some(r) = self.renderer.as_mut() {
                    r.settle();
                }
            }
        } else {
            self.request_redraw();
        }
    }

    /// One frame: advance the transition, draw, schedule the next only while
    /// animating — idle costs nothing.
    fn draw(&mut self) -> bool {
        let Some(renderer) = self.renderer.as_mut() else {
            return false;
        };
        let animating = renderer.step();
        let t = Instant::now();
        crate::watchdog::draw(1);
        let result = renderer.draw_frame();
        crate::watchdog::draw(0);
        let took = t.elapsed();
        if took > Duration::from_millis(300) {
            log::warn!("wallpaper draw took {took:?}");
        }
        match result {
            Ok(()) => {}
            Err(wgpu::SurfaceError::Lost) | Err(wgpu::SurfaceError::Outdated) => {
                log::warn!("wallpaper surface lost/outdated, reconfiguring");
                let (w, h) = renderer.size;
                renderer.resize(w, h);
            }
            Err(wgpu::SurfaceError::OutOfMemory) => {
                log::error!("gpu out of memory, exiting");
                return true;
            }
            Err(e) => {
                if self.draw_errs < 3 {
                    self.draw_errs += 1;
                    log::warn!("wallpaper draw err #{}: {e:?}", self.draw_errs);
                }
            }
        }
        if animating {
            self.request_redraw();
        }
        false
    }

    fn request_redraw(&mut self) {
        if !self.frame_pending {
            self.frame_pending = true;
            self.requested_at = Instant::now();
            let surface = self.layer.wl_surface().clone();
            self.layer.wl_surface().frame(&self.qh, surface);
            self.layer.commit();
        }
    }

    /// Bring up the GPU now that we know the surface size. Never decodes —
    /// `seed` is an already-decoded image that arrived from a worker.
    fn init_gpu(&mut self, conn: &Connection, seed: Option<&DecodedImage>) -> bool {
        let t = std::time::Instant::now();
        let instance = GfxContext::new_instance();
        let (display, window) = raven_wayland::raw_handles(conn, self.layer.wl_surface());
        let surface = match unsafe { GfxContext::create_surface(&instance, display, window) } {
            Ok(s) => s,
            Err(e) => {
                log::error!("wallpaper surface: {e}");
                return false;
            }
        };
        let ctx = match GfxContext::init(instance, &surface, wgpu::PowerPreference::HighPerformance)
        {
            Ok(ctx) => ctx,
            Err(e) => {
                log::error!("gpu init: {e}");
                return false;
            }
        };

        let renderer = match Renderer::new(
            Arc::clone(&ctx),
            surface,
            (self.width, self.height),
            seed,
        ) {
            Ok(r) => r,
            Err(e) => {
                log::error!("renderer: {e}");
                return false;
            }
        };
        log::info!("wallpaper gpu init took {}ms", t.elapsed().as_millis());
        self.renderer = Some(renderer);
        true
    }

    /// The path to show at startup: the configured wallpaper, else the first
    /// file in the provider directory — resolved without decoding.
    fn initial_path(&self, service: &WallpaperService) -> Option<PathBuf> {
        let configured = service.config().wallpaper.clone();
        if !configured.as_os_str().is_empty() && configured.is_file() {
            return Some(configured);
        }
        service.provider().list().into_iter().next().map(|i| i.path)
    }

    /// Apply an already-decoded wallpaper: transition, persist, draw. Called
    /// from the main thread only — decoding happened on a worker.
    pub fn apply_decoded(
        &mut self,
        service: &mut WallpaperService,
        path: PathBuf,
        img: DecodedImage,
        mode: Option<u32>,
        origin: Option<[f32; 2]>,
    ) -> Response {
        // Keep a small CPU copy for the lockscreen backdrop while the full
        // image is still in hand — it is never decoded again later.
        self.backdrop_seed = Some(Arc::new(raven_decode::ops::downscale(
            &img,
            raven_decode::ops::BACKDROP_W,
        )));
        if self.renderer.is_none() {
            self.pending_decoded = Some((path, img));
            return Response::Ok;
        }
        let renderer = self.renderer.as_mut().expect("checked above");
        // Explicit CLI mode wins; otherwise the configured style decides.
        let resolved = service.config().animation.resolve(mode);
        let result = match resolved {
            ResolvedAnimation::Instant => {
                log::info!("wallpaper transition instant");
                renderer.set_wallpaper_instant(&img)
            }
            ResolvedAnimation::Effect(m) => {
                log::info!("wallpaper transition effect {m}");
                renderer.set_wallpaper(&img, Some(m), origin)
            }
        };
        if let Err(e) = result {
            return Response::Err(e.to_string());
        }
        if let Err(e) = service.set_current(path.clone()) {
            log::warn!("save config: {e}");
        }
        self.current = Some(path);
        // Draw on the next frame callback — acquiring a swapchain image here
        // (outside frame pacing) can block the event loop forever.
        self.request_redraw();
        Response::Ok
    }

    /// Next wallpaper path without applying it (interval scheduler, else
    /// plain round-robin over the folder). Decoding is the caller's job.
    pub fn next_path(&mut self, service: &mut WallpaperService) -> Option<PathBuf> {
        if let Some(next) = service.next_interval() {
            return Some(next);
        }
        let items = service.provider().list();
        if items.is_empty() {
            return None;
        }
        let idx = self
            .current
            .as_ref()
            .and_then(|c| items.iter().position(|i| &i.path == c))
            .map(|i| (i + 1) % items.len())
            .unwrap_or(0);
        Some(items[idx].path.clone())
    }

    pub fn status(&self) -> Response {
        Response::OkMsg(
            self.current
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "none".into()),
        )
    }

    /// The downscaled current wallpaper, for a lockscreen backdrop.
    pub fn backdrop_seed(&self) -> Option<Arc<DecodedImage>> {
        self.backdrop_seed.clone()
    }
}
