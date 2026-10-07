//! The session-lock screen: one wgpu surface per output, painted over
//! everything while `ext-session-lock` is held. The compositor hides all
//! other surfaces beneath the lock; if the shell dies while locked the
//! compositor unlocks again (a dead lock client fails open, per protocol).

use std::sync::Arc;

use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_gfx::{configure_surface, pick_present_mode, DrawCmd, DrawList, GfxContext, UiRenderer};
use smithay_client_toolkit::compositor::{CompositorState, SurfaceData};
use smithay_client_toolkit::reexports::protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1;
use smithay_client_toolkit::session_lock::{SessionLock, SessionLockSurface, SessionLockSurfaceData};
use raven_ui::Theme;
use raven_wayland::session_lock::{create_lock_surfaces, resolve_lock_size};
use wayland_client::protocol::{wl_output::WlOutput, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, QueueHandle};

pub struct LockScreen {
    lock: SessionLock,
    surfaces: Vec<LockSurface>,
}

struct LockSurface {
    sls: SessionLockSurface,
    /// Lazily built on the first configure — the swapchain needs the size.
    gfx: Option<Gfx>,
    size: (u32, u32),
}

struct Gfx {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    ctx: Arc<GfxContext>,
    ui: UiRenderer,
}

impl LockScreen {
    pub fn new(lock: SessionLock) -> Self {
        Self {
            lock,
            surfaces: Vec::new(),
        }
    }

    /// One lock surface per output, created once the compositor reports
    /// the lock as active.
    pub fn add_surfaces<D>(
        &mut self,
        compositor: &CompositorState,
        outputs: impl Iterator<Item = WlOutput>,
        qh: &QueueHandle<D>,
    ) -> usize
    where
        D: Dispatch<
                ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
                SessionLockSurfaceData,
            > + Dispatch<WlSurface, SurfaceData>
            + 'static,
    {
        let created = create_lock_surfaces(&self.lock, compositor, outputs, qh);
        let count = created.len();
        self.surfaces.extend(created.into_iter().map(|sls| LockSurface {
            sls,
            gfx: None,
            size: (0, 0),
        }));
        count
    }

    /// Feed a configure for `surface`; returns false when it is not ours.
    pub fn configure(
        &mut self,
        conn: &Connection,
        surface: &WlSurface,
        new_size: (u32, u32),
        fallback: (u32, u32),
        theme: &Theme,
    ) -> bool {
        for slot in self.surfaces.iter_mut() {
            if slot.sls.wl_surface() == surface {
                slot.configure(conn, new_size, fallback, theme);
                return true;
            }
        }
        false
    }

    /// Drop the surfaces, then release the lock. Order matters: sctk
    /// unlocks only via this explicit call — dropping a still-locked
    /// handle destroys without unlocking, which fails secure.
    pub fn unlock(&mut self) {
        self.surfaces.clear();
        self.lock.unlock();
    }
}

impl LockSurface {
    fn configure(
        &mut self,
        conn: &Connection,
        new_size: (u32, u32),
        fallback: (u32, u32),
        theme: &Theme,
    ) {
        if let Err(e) = self.ensure_gfx(conn) {
            log::warn!("lock surface init: {e}");
            return;
        }
        let size = resolve_lock_size(new_size, self.size, fallback);
        self.size = size;
        let Some(gfx) = self.gfx.as_mut() else {
            return;
        };
        if gfx.config.width != size.0 || gfx.config.height != size.1 {
            gfx.config.width = size.0;
            gfx.config.height = size.1;
            if !configure_surface(&gfx.surface, &gfx.ctx, &mut gfx.config) {
                log::warn!("lock surface configure skipped (no capabilities)");
                return;
            }
        }
        self.draw(theme);
    }

    fn ensure_gfx(&mut self, conn: &Connection) -> Result<(), String> {
        if self.gfx.is_some() {
            return Ok(());
        }
        let instance = GfxContext::new_instance();
        let (display, window) = raven_wayland::raw_handles(conn, self.sls.wl_surface());
        let surface = unsafe { GfxContext::create_surface(&instance, display, window) }
            .map_err(|e| e.to_string())?;
        let ctx = GfxContext::init(instance, &surface, wgpu::PowerPreference::HighPerformance)
            .map_err(|e| e.to_string())?;
        let format = ctx.surface_format(&surface);
        let caps = surface.get_capabilities(&ctx.adapter);
        let mut config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: 1,
            height: 1,
            present_mode: pick_present_mode(&caps),
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: vec![],
            desired_maximum_frame_latency: 3,
        };
        if !configure_surface(&surface, &ctx, &mut config) {
            return Err("surface reports no capabilities".into());
        }
        let ui = UiRenderer::new(ctx.clone(), format);
        self.gfx = Some(Gfx {
            surface,
            config,
            ctx,
            ui,
        });
        Ok(())
    }

    fn draw(&mut self, theme: &Theme) {
        let mut list = DrawList::default();
        paint(&mut list, self.size, theme);
        let cmds: &[DrawCmd] = &list.cmds;
        let Some(gfx) = self.gfx.as_mut() else {
            return;
        };
        if let Err(e) = present(gfx, self.size, cmds) {
            match e {
                wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated => {
                    if configure_surface(&gfx.surface, &gfx.ctx, &mut gfx.config) {
                        let _ = present(gfx, self.size, cmds);
                    }
                }
                wgpu::SurfaceError::OutOfMemory => {
                    log::error!("lock surface: out of memory");
                }
                other => log::warn!("lock surface: {other}"),
            }
        }
    }
}

fn present(
    gfx: &mut Gfx,
    size: (u32, u32),
    cmds: &[DrawCmd],
) -> Result<(), wgpu::SurfaceError> {
    let frame = gfx.surface.get_current_texture()?;
    let view = frame.texture.create_view(&Default::default());
    let mut encoder = gfx
        .ctx
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("lock encoder"),
        });
    gfx.ui.render(&mut encoder, &view, size, cmds);
    gfx.ctx.queue.submit([encoder.finish()]);
    frame.present();
    Ok(())
}

/// Dimmed, near-black cover with a centered theme card — unmistakably
/// raven on top rather than a black compositor, and the card keeps the
/// accent color visible for screenshots.
fn paint(list: &mut DrawList, size: (u32, u32), theme: &Theme) {
    let (w, h) = (size.0 as f32, size.1 as f32);
    list.fill_rect(Rect::new(0.0, 0.0, w, h), Color::new(0.04, 0.04, 0.06, 1.0), 0.0);
    let cw = w.clamp(1.0, 560.0);
    let ch = h.clamp(1.0, 280.0);
    let card = Rect::new((w - cw) * 0.5, (h - ch) * 0.5, cw, ch);
    list.fill_rect(card, theme.surface, 24.0);
    list.stroke_rect(card, theme.accent, 24.0, 2.0);
}
