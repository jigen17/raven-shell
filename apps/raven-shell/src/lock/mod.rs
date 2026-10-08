//! The session-lock screen: one wgpu surface per output, painted over
//! everything while `ext-session-lock` is held. The compositor hides all
//! other surfaces beneath the lock; if the shell dies while locked the
//! compositor unlocks again (a dead lock client fails open, per protocol).

use std::sync::Arc;

use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_gfx::{configure_surface, pick_present_mode, DrawCmd, DrawList, GfxContext, UiRenderer};
use raven_wayland::lock::{LockId, LockManager};
use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::session_lock::SessionLock;
use raven_ui::Theme;
use wayland_client::protocol::{wl_output::WlOutput, wl_surface::WlSurface};
use wayland_client::{Connection, QueueHandle};
use wayland_client::Dispatch;
use smithay_client_toolkit::compositor::SurfaceData;
use smithay_client_toolkit::reexports::protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1;
use smithay_client_toolkit::session_lock::SessionLockSurfaceData;

pub struct LockScreen {
    manager: LockManager,
    /// One GPU pipeline per managed surface, created lazily on first
    /// configure. Parallel in creation order to the manager's entries.
    gfx: Vec<Option<Gfx>>,
    /// Ids in creation order so `gfx[i]` pairs with the surface that
    /// was pushed at the same position.
    ids: Vec<LockId>,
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
            manager: LockManager::new(lock),
            gfx: Vec::new(),
            ids: Vec::new(),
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
        D: Dispatch<ext_session_lock_surface_v1::ExtSessionLockSurfaceV1, SessionLockSurfaceData>
            + Dispatch<WlSurface, SurfaceData>
            + 'static,
    {
        let created = self.manager.create_surfaces(compositor, outputs, qh);
        let count = created.len();
        self.ids.extend(created);
        for _ in 0..count {
            self.gfx.push(None);
        }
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
        let Some(c) = self.manager.configure(surface, new_size, fallback) else {
            return false;
        };
        let Some(idx) = self.ids.iter().position(|&id| id == c.id) else {
            return false;
        };
        let Some(sls) = self.manager.surface(c.id).cloned() else {
            return false;
        };
        if self.gfx[idx].is_none() {
            match Gfx::new(conn, &sls) {
                Ok(g) => self.gfx[idx] = Some(g),
                Err(e) => {
                    log::warn!("lock surface init: {e}");
                    return true;
                }
            }
        }
        let size = c.size;
        let Some(gfx) = self.gfx[idx].as_mut() else {
            return true;
        };
        if gfx.config.width != size.0 || gfx.config.height != size.1 {
            gfx.config.width = size.0;
            gfx.config.height = size.1;
            if !configure_surface(&gfx.surface, &gfx.ctx, &mut gfx.config) {
                log::warn!("lock surface configure skipped (no capabilities)");
                return true;
            }
        }
        draw_one(gfx, size, theme);
        true
    }

    fn draw_one(gfx: &mut Gfx, size: (u32, u32), theme: &Theme) {
        let mut list = DrawList::default();
        paint(&mut list, size, theme);
        let cmds: &[DrawCmd] = &list.cmds;
        if let Err(e) = present(gfx, size, cmds) {
            match e {
                wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated => {
                    if configure_surface(&gfx.surface, &gfx.ctx, &mut gfx.config) {
                        let _ = present(gfx, size, cmds);
                    }
                }
                wgpu::SurfaceError::OutOfMemory => {
                    log::error!("lock surface: out of memory");
                }
                other => log::warn!("lock surface: {other}"),
            }
        }
    }

    /// Drop the surfaces, then release the lock. Order matters: sctk
    /// unlocks only via this explicit call — dropping a still-locked
    /// handle destroys without unlocking, which fails secure.
    pub fn unlock(self) {
        self.manager.unlock();
    }
}

impl Gfx {
    fn new(conn: &Connection, sls: &smithay_client_toolkit::session_lock::SessionLockSurface) -> Result<Self, String> {
        let instance = GfxContext::new_instance();
        let (display, window) = raven_wayland::raw_handles(conn, sls.wl_surface());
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
        Ok(Gfx {
            surface,
            config,
            ctx,
            ui,
        })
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
