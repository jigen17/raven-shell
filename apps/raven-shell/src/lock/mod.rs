//! The session-lock screen: one wgpu surface per output, painted over
//! everything while `ext-session-lock` is held. The compositor hides all
//! other surfaces beneath the lock; if the shell dies while locked the
//! compositor unlocks again (a dead lock client fails open, per protocol).
//!
//! The face of the lock is the session's wallpaper, blurred behind a
//! scrim, with a Material card carrying who is locked in and the password
//! field — Enter runs PAM, a wrong password comes back as an error line.

use std::sync::Arc;

use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_decode::DecodedImage;
use raven_gfx::{
    configure_surface, pick_present_mode, upload_rgba, DrawCmd, DrawList, GfxContext, TextureId,
    UiRenderer,
};
use raven_ui::layout::{Column, Justify, Rectangle, Size, Text, Widget};
use raven_ui::{text, FieldEvent, TextInput, Theme, Ui, Weight};
use raven_wayland::lock::{LockId, LockManager};
use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::reexports::protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1;
use smithay_client_toolkit::session_lock::{SessionLock, SessionLockSurfaceData};
use wayland_client::protocol::{wl_output::WlOutput, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, QueueHandle};

use crate::auth::{hex, lock as padlock, Field};
use crate::media::cover_uv;
use crate::Shell;

/// Focus slot for the password field. Distinct from the polkit dialog's:
/// the shell runs one `Ui`, and a prompt arriving while locked must not
/// be able to claim the slot the lockscreen is typing into.
pub const FIELD_ID: u64 = 0xb0c1_0001;

/// The card's outer size — content is centered inside it.
const CARD_W: f32 = 440.0;
const CARD_H: f32 = 440.0;

/// Gaussian sigma for the backdrop, in the downscaled copy's pixels.
/// The GPU then scales that copy up to output size, which spreads the
/// blur further on screen.
const BACKDROP_SIGMA: f32 = 3.5;

/// Where the password field sits inside the card's content column —
/// [`LockScreen::field_rect`] walks the same tree paint uses.
const FIELD_INDEX: usize = 3;

/// Red for the error line (the themes carry no dedicated error color).
const ERROR: Color = Color::new(0.94, 0.33, 0.31, 1.0);

/// What the field asked the shell to do this frame.
pub enum Action {
    None,
    /// Enter with a password in the box: run it through PAM.
    Submit(String),
}

pub struct LockScreen {
    manager: LockManager,
    /// One GPU pipeline per managed surface, created lazily on first
    /// configure. Parallel in creation order to the manager's entries.
    gfx: Vec<Option<Gfx>>,
    /// Ids in creation order so `gfx[i]` pairs with the surface that
    /// was pushed at the same position.
    ids: Vec<LockId>,
    qh: QueueHandle<Shell>,
    field: TextInput,
    /// Who is locked in — shown on the card, used for the PAM attempt.
    user: String,
    /// The wallpaper copy, blurred once per lock: the shared wallpaper
    /// surface's textures are not reachable from these surfaces.
    backdrop: Option<Arc<DecodedImage>>,
    /// The status line under the field: `(text, is_error)`.
    message: Option<(String, bool)>,
    /// A PAM attempt is in flight — the field stops taking input.
    busy: bool,
    attempts: u32,
}

struct Gfx {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    ctx: Arc<GfxContext>,
    ui: UiRenderer,
    wl: WlSurface,
    /// The blurred wallpaper, uploaded in this surface's own context —
    /// one `GfxContext` per output, so nothing is shared between them.
    backdrop: Option<(wgpu::TextureView, TextureId, f32)>,
    frame_pending: bool,
    dirty: bool,
}

impl LockScreen {
    pub fn new(lock: SessionLock, qh: QueueHandle<Shell>) -> Self {
        Self {
            manager: LockManager::new(lock),
            gfx: Vec::new(),
            ids: Vec::new(),
            qh,
            field: TextInput::new(FIELD_ID).placeholder("Password").secret(),
            user: username(),
            backdrop: None,
            message: None,
            busy: false,
            attempts: 0,
        }
    }

    /// Who is locked in.
    pub fn user(&self) -> &str {
        &self.user
    }

    /// Blur the shell's wallpaper copy into this lock's backdrop. Called
    /// once at lock time, before the surfaces exist — the cost lands
    /// before anything is on screen.
    pub fn set_backdrop(&mut self, seed: Option<Arc<DecodedImage>>) {
        self.backdrop = seed.map(|seed| Arc::new(raven_decode::ops::blur(&seed, BACKDROP_SIGMA)));
        self.mark_dirty();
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
            + Dispatch<WlSurface, smithay_client_toolkit::compositor::SurfaceData>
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
            match Gfx::new(conn, sls.wl_surface().clone()) {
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
        // First present: a fresh swapchain's acquire cannot block, and
        // without a buffer the surface never maps.
        self.draw_idx(idx, theme);
        true
    }

    /// The keyboard while the session is locked: the field owns every
    /// key. Enter hands the password to the shell for PAM.
    pub fn interact(&mut self, ui: &mut Ui, theme: &Theme) -> Action {
        if self.busy {
            return Action::None;
        }
        let size = self.size();
        let rect = self.field_rect(size, theme);
        let focus_before = self.field.focused();
        let ev = self.field.interact(ui, rect);
        // Text and caret are the only things input can move here — mark
        // on exactly those, not on every event that passed.
        if ev != FieldEvent::None || self.field.focused() != focus_before {
            self.mark_dirty();
        }
        // The lock cannot be dismissed: the field keeps focus for as long
        // as the session is locked (a click-away must not strand it).
        if !self.field.focused() {
            ui.focus(FIELD_ID);
            self.mark_dirty();
        }
        match ev {
            FieldEvent::Submitted => {
                let password = self.field.text().to_string();
                if password.is_empty() {
                    self.set_message("Enter your password".into(), false);
                    return Action::None;
                }
                self.field.clear();
                self.message = None;
                self.busy = true;
                self.mark_dirty();
                Action::Submit(password)
            }
            _ => Action::None,
        }
    }

    /// PAM is running — the card shows the busy line.
    pub fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
        self.mark_dirty();
    }

    /// The attempt came back wrong: clear the box, keep the screen up.
    pub fn auth_failed(&mut self) {
        self.attempts += 1;
        self.busy = false;
        self.field.clear();
        let text = if self.attempts > 1 {
            format!("Wrong password (attempt {})", self.attempts)
        } else {
            "Wrong password".into()
        };
        self.set_message(text, true);
    }

    /// The attempt ended without a verdict (PAM wouldn't run): drop the
    /// busy line, clear the box, say what happened.
    pub fn auth_error(&mut self, text: &str) {
        self.busy = false;
        self.field.clear();
        self.set_message(text.into(), true);
    }

    /// A `PAM_ERROR_MSG` / `PAM_TEXT_INFO` line for the status slot.
    pub fn set_message(&mut self, text: String, is_error: bool) {
        self.message = Some((text, is_error));
        self.mark_dirty();
    }

    /// Note that something on screen changed: every output repaints.
    pub fn mark_dirty(&mut self) {
        for gfx in self.gfx.iter_mut().flatten() {
            gfx.dirty = true;
        }
    }

    /// Ask for frame callbacks wherever a repaint is pending. Drawing
    /// happens in the callback — acquiring a swapchain image outside
    /// frame pacing blocks the event loop.
    pub fn pump(&mut self) {
        for gfx in self.gfx.iter_mut().flatten() {
            if gfx.dirty && !gfx.frame_pending && gfx.config.width > 1 {
                gfx.frame_pending = true;
                let wl = gfx.wl.clone();
                gfx.wl.frame(&self.qh, wl);
                gfx.wl.commit();
            }
        }
    }

    /// Whether `surface` is one of this lock's outputs.
    pub fn owns(&self, surface: &WlSurface) -> bool {
        self.gfx.iter().flatten().any(|g| &g.wl == surface)
    }

    /// The compositor wants the next frame on `surface`. Returns false
    /// when the surface belongs to another locker.
    pub fn handle_frame(&mut self, surface: &WlSurface, theme: &Theme) -> bool {
        let Some(idx) = self
            .gfx
            .iter()
            .position(|g| g.as_ref().is_some_and(|g| &g.wl == surface))
        else {
            return false;
        };
        {
            let Some(gfx) = self.gfx[idx].as_mut() else {
                return true;
            };
            gfx.frame_pending = false;
            if !gfx.dirty {
                return true;
            }
        }
        self.draw_idx(idx, theme);
        true
    }

    /// The size of the first configured output — the card and the field's
    /// hit area are measured against it.
    fn size(&self) -> (u32, u32) {
        self.gfx
            .iter()
            .flatten()
            .next()
            .map(|g| (g.config.width, g.config.height))
            .unwrap_or((0, 0))
    }

    /// Upload the backdrop into this surface's own context, once.
    fn upload_backdrop(&mut self, idx: usize) {
        let Self { backdrop, gfx, .. } = self;
        let Some(gfx) = gfx[idx].as_mut() else {
            return;
        };
        if gfx.backdrop.is_some() {
            return;
        }
        let Some(img) = backdrop.as_deref() else {
            return;
        };
        match upload_rgba(&gfx.ctx, img, "lock backdrop") {
            Ok((view, aspect)) => {
                let id = gfx.ui.register_texture(&view);
                gfx.backdrop = Some((view, id, aspect));
            }
            Err(e) => log::warn!("lock backdrop upload: {e}"),
        }
    }

    /// Paint and present one output.
    fn draw_idx(&mut self, idx: usize, theme: &Theme) {
        let Some(gfx) = self.gfx[idx].as_ref() else {
            return;
        };
        let size = (gfx.config.width, gfx.config.height);
        self.upload_backdrop(idx);
        // The glyph atlas is shared while the texture slot is per-renderer:
        // without a flush this surface has no atlas bound yet, and
        // `text::draw` would skip every glyph on the first frame.
        if let Some(gfx) = self.gfx[idx].as_mut() {
            text::flush(&mut gfx.ui);
        }
        let bg = self
            .gfx[idx]
            .as_ref()
            .and_then(|g| g.backdrop.as_ref().map(|(_, id, aspect)| (*id, *aspect)));
        let mut list = DrawList::default();
        self.paint(&mut list, size, theme, bg);
        let cmds: &[DrawCmd] = &list.cmds;
        let Some(gfx) = self.gfx[idx].as_mut() else {
            return;
        };
        gfx.dirty = false;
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

    fn paint(
        &self,
        list: &mut DrawList,
        size: (u32, u32),
        theme: &Theme,
        bg: Option<(TextureId, f32)>,
    ) {
        let (w, h) = (size.0 as f32, size.1 as f32);
        // Canvas behind an absent backdrop — the lock must never show a
        // transparent hole, whatever the wallpaper is doing.
        list.fill_rect(Rect::new(0.0, 0.0, w, h), Color::new(0.06, 0.06, 0.09, 1.0), 0.0);
        if let Some((tex, aspect)) = bg {
            list.quad(tex, Rect::new(0.0, 0.0, w, h), cover_uv(aspect, w, h), Color::WHITE);
        }
        // Scrim: the card stays legible over any picture underneath.
        list.fill_rect(
            Rect::new(0.0, 0.0, w, h),
            Color::new(0.0, 0.0, 0.0, 0.45),
            0.0,
        );
        let card = self.card_rect(size);
        self.card_tree(theme).draw(list, theme, card);
    }

    /// Where the card lands: centered, clamped to the output.
    fn card_rect(&self, size: (u32, u32)) -> Rect {
        let (w, h) = (size.0 as f32, size.1 as f32);
        let cw = CARD_W.min((w - 48.0).max(200.0));
        let ch = CARD_H.min((h - 48.0).max(200.0));
        Rect::new(
            ((w - cw) * 0.5).max(0.0),
            ((h - ch) * 0.5).max(0.0),
            cw,
            ch,
        )
    }

    /// The card as a tree: avatar, name, purpose, the password field and
    /// the status line. [`LockScreen::field_rect`] walks this same tree,
    /// so the hit area can never drift from what's on screen.
    fn card_tree(&self, theme: &Theme) -> Rectangle<'_> {
        let status = self.status_text();
        let status_color = self.status_color(theme);
        let content = Column::new()
            .gap(20.0)
            .justify(Justify::Center)
            .child(Avatar {
                side: 88.0,
                letter: self.initial(),
            })
            .child(
                Text::new(self.user.clone())
                    .size(32.0)
                    .color(theme.text)
                    .weight(Weight::Heavy)
                    .font(theme.font)
                    .wrap(376.0),
            )
            .child(
                Text::new("Enter your password to unlock")
                    .size(16.0)
                    .color(theme.text_dim)
                    .font(theme.font)
                    .wrap(376.0),
            )
            .child(Field {
                input: &self.field,
                h: 64.0,
            })
            .child(Text::new(status).size(12.0).color(status_color).font(theme.font));
        Rectangle::new()
            .width(Size::Parent)
            .height(Size::Parent)
            .fill(theme.background)
            .radius(48.0)
            .border(0.0, Color::TRANSPARENT)
            .padding(32.0)
            .elevated()
            .child(content)
    }

    /// Where the password field landed — the same tree `paint` draws,
    /// walked down to the field leaf instead of hand-measured.
    fn field_rect(&self, size: (u32, u32), theme: &Theme) -> Rect {
        let empty = Rect::new(0.0, 0.0, 0.0, 0.0);
        let root = self.card_tree(theme);
        let content = root.place(self.card_rect(size));
        let Some(area) = content.first().copied() else {
            return empty;
        };
        let Some(col) = root.child_widget() else {
            return empty;
        };
        col.place(area).get(FIELD_INDEX).copied().unwrap_or(empty)
    }

    fn initial(&self) -> String {
        self.user
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "?".into())
    }

    fn status_text(&self) -> String {
        if self.busy {
            return "Checking…".into();
        }
        self.message
            .as_ref()
            .map(|(t, _)| t.clone())
            .unwrap_or_default()
    }

    fn status_color(&self, theme: &Theme) -> Color {
        match (&self.message, self.busy) {
            (Some((_, true)), _) => ERROR,
            (Some(_), false) => theme.accent,
            _ => theme.text_dim,
        }
    }

    /// Drop the surfaces, then release the lock. Order matters: sctk
    /// unlocks only via this explicit call — dropping a still-locked
    /// handle destroys without unlocking, which fails secure.
    pub fn unlock(self) {
        self.manager.unlock();
    }
}

/// The locked-in user: `$USER`, with a neutral fallback for environments
/// that don't set it.
fn username() -> String {
    std::env::var("USER").unwrap_or_else(|_| "user".to_string())
}

/// The card's identity mark: the user's initial in a Material tonal
/// circle, badged with the same padlock the polkit card carries.
struct Avatar {
    side: f32,
    letter: String,
}

impl Widget for Avatar {
    fn width(&self) -> Size {
        Size::Fixed(self.side)
    }
    fn height(&self) -> Size {
        Size::Fixed(self.side)
    }
    fn draw(&self, list: &mut DrawList, theme: &Theme, area: Rect) {
        let s = self.side.min(area.w).min(area.h);
        let (x, y) = (area.x, area.y);
        list.fill_rect(Rect::new(x, y, s, s), hex("#d0bcff"), s * 0.5);
        if let Some(c) = self.letter.chars().next() {
            let px = s * 0.44;
            let label = c.to_uppercase().to_string();
            let tw = text::width(&label, px, theme.font, Weight::Heavy);
            text::draw(
                list,
                &label,
                x + (s - tw) * 0.5,
                y + (s - px * 1.25) * 0.5,
                px,
                hex("#381e72"),
                theme.font,
                Weight::Heavy,
            );
        }
        // Credential badge, ringed in the card's own background so it
        // reads as pinned onto the circle.
        let bs = (s * 0.40).min(36.0);
        let bx = x + s - bs - 4.0;
        let by = y + s - bs - 4.0;
        list.stroke_rect(
            Rect::new(bx - 3.0, by - 3.0, bs + 6.0, bs + 6.0),
            theme.background,
            (bs + 6.0) * 0.5,
            4.0,
        );
        list.fill_rect(Rect::new(bx, by, bs, bs), theme.accent, bs * 0.5);
        padlock(list, bx, by, bs, Color::WHITE);
    }
}

impl Gfx {
    fn new(conn: &Connection, wl: WlSurface) -> Result<Self, String> {
        let instance = GfxContext::new_instance();
        let (display, window) = raven_wayland::raw_handles(conn, &wl);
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
            wl,
            backdrop: None,
            frame_pending: false,
            dirty: true,
        })
    }
}

fn present(
    gfx: &mut Gfx,
    size: (u32, u32),
    cmds: &[DrawCmd],
) -> Result<(), wgpu::SurfaceError> {
    // Glyphs rasterized while this frame was painted are still only in
    // the CPU atlas — upload them before the pass samples slot SHARED.
    raven_ui::text::flush(&mut gfx.ui);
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
