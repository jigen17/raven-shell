//! The polkit password dialog: the popup Raven draws for a held
//! `BeginAuthentication` request. The agent itself only ever talks to the
//! bus — this panel is its face: what's being asked, who's asking, a
//! password field, and submit/cancel. A wrong password comes back as an
//! error line while the request stays held; the dialog closes on success,
//! on an external dismissal, or on Esc (which cancels the request).

use std::sync::Arc;

use raven_core::anim::Tween;
use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_gfx::{DrawList, GfxContext, UiRenderer};
use raven_services::dbus::polkit::{AuthRequest, PASSWORD_REJECTED};
use raven_ui::{text, FieldEvent, Key, TextInput, Theme, Ui};
use smithay_client_toolkit::shell::wlr_layer::LayerSurface;
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::Connection;

/// Card size in logical px — the shell asks the compositor for exactly this.
pub const CARD: (u32, u32) = (640, 300);

const PAD: f32 = 28.0;
const FIELD_H: f32 = 46.0;

/// Focus slot for the password field (one global `Ui`, one slot).
const FIELD_ID: u64 = 0xa017_0001;

/// What happened during `interact` this frame.
pub enum Action {
    None,
    /// Esc: cancel the held request and close.
    Cancel,
    /// Enter with a non-empty field: send the password to the helper.
    Submit(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Hidden,
    Opening,
    Open,
    Closing,
    /// Waiting for the last present's frame callback before unmapping
    /// (same flush dance as the media panel — never strand a callback).
    Flushing,
}

pub struct AuthPanel {
    pub layer: LayerSurface,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    ctx: Arc<GfxContext>,
    ui_renderer: UiRenderer,
    pub size: (u32, u32),
    pub configured: bool,
    phase: Phase,
    tween: Tween,
    opacity: f32,
    scale: f32,
    font_px: f32,
    font_small: f32,
    pub frame_pending: bool,
    pub needs_redraw: bool,
    flush_wait: f32,
    /// The held request this dialog answers.
    pub req: AuthRequest,
    field: TextInput,
    /// Waiting for [`raven_services::dbus::polkit::PolkitHandle::respond`]
    /// to report back — input is frozen so the password can't be resubmitted.
    busy: bool,
    error: Option<String>,
}

impl AuthPanel {
    /// Build the surface wrapper and GPU pipeline for `layer`. The wgpu
    /// surface starts at 1×1 until the first configure arrives.
    pub fn create(conn: &Connection, layer: LayerSurface, req: AuthRequest) -> Result<Self, String> {
        let instance = GfxContext::new_instance();
        let (display, window) = raven_wayland::raw_handles(conn, layer.wl_surface());
        let surface = unsafe { GfxContext::create_surface(&instance, display, window) }
            .map_err(|e| e.to_string())?;
        let ctx =
            GfxContext::init(instance, &surface, wgpu::PowerPreference::HighPerformance)
                .map_err(|e| e.to_string())?;
        let format = ctx.surface_format(&surface);
        let caps = surface.get_capabilities(&ctx.adapter);
        let mut config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: 1,
            height: 1,
            present_mode: raven_gfx::pick_present_mode(&caps),
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: vec![],
            desired_maximum_frame_latency: 3,
        };
        if !raven_gfx::configure_surface(&surface, &ctx, &mut config) {
            return Err("surface reports no capabilities".into());
        }
        let ui_renderer = UiRenderer::new(ctx.clone(), format);
        let theme = Theme::dark();
        Ok(Self {
            layer,
            surface,
            config,
            ctx,
            ui_renderer,
            size: (0, 0),
            configured: false,
            phase: Phase::Hidden,
            tween: Tween::new(0.0, 1.0, 0.16),
            opacity: 0.0,
            scale: 0.96,
            font_px: theme.font_size,
            font_small: theme.font_size_small,
            frame_pending: false,
            needs_redraw: false,
            flush_wait: 0.0,
            req,
            field: TextInput::new(FIELD_ID).placeholder("Password").secret(),
            busy: false,
            error: None,
        })
    }

    pub fn is_visible(&self) -> bool {
        self.phase != Phase::Hidden
    }

    pub fn is_animating(&self) -> bool {
        matches!(
            self.phase,
            Phase::Opening | Phase::Closing | Phase::Flushing
        )
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    /// Adopt a new prompt: fresh field, no stale error, focus taken.
    pub fn set_request(&mut self, req: AuthRequest) {
        self.req = req;
        self.field.clear();
        self.error = None;
        self.busy = false;
    }

    /// Begin (or replay) the open animation and claim the keyboard focus.
    pub fn open(&mut self, ui: &mut Ui) {
        self.phase = Phase::Opening;
        self.tween = Tween::new(0.0, 1.0, 0.16);
        self.prewarm();
        self.needs_redraw = true;
        ui.focus(FIELD_ID);
    }

    /// Adopt the shell's theme; redraw when on screen.
    pub fn apply_theme(&mut self, theme: &Theme) {
        if self.font_px != theme.font_size || self.font_small != theme.font_size_small {
            self.font_px = theme.font_size;
            self.font_small = theme.font_size_small;
            self.prewarm();
        }
        if self.is_visible() {
            self.needs_redraw = true;
        }
    }

    /// Fade out, then flush the last present's frame callback before unmapping.
    pub fn request_close(&mut self) {
        if matches!(self.phase, Phase::Opening | Phase::Open) {
            self.phase = Phase::Closing;
            self.tween = Tween::new(0.0, 1.0, 0.13);
            self.needs_redraw = true;
        }
    }

    pub fn advance(&mut self, dt: f32) {
        match self.phase {
            Phase::Opening => {
                self.opacity = self.tween.advance(dt);
                self.scale = 0.96 + 0.04 * self.opacity;
                if self.tween.done() {
                    self.phase = Phase::Open;
                    self.opacity = 1.0;
                    self.scale = 1.0;
                }
                self.needs_redraw = true;
            }
            Phase::Closing => {
                self.opacity = 1.0 - self.tween.advance(dt);
                if self.tween.done() {
                    self.phase = Phase::Flushing;
                    self.flush_wait = 0.0;
                    self.needs_redraw = false;
                } else {
                    self.needs_redraw = true;
                }
            }
            Phase::Flushing => {
                self.flush_wait += dt;
                if self.flush_wait > 2.0 {
                    log::warn!("auth frame flush timed out, unmapping anyway");
                    self.unmap();
                }
            }
            Phase::Open | Phase::Hidden => {}
        }
    }

    fn unmap(&mut self) {
        let surface = self.layer.wl_surface();
        surface.attach(None, 0, 0);
        surface.commit();
        self.phase = Phase::Hidden;
        self.opacity = 0.0;
        self.frame_pending = false;
        self.needs_redraw = false;
        self.configured = false;
    }

    /// A popup's configure echoes the size we asked for; until one arrives
    /// our own CARD request is the sensible guess.
    pub fn configure(&mut self, width: u32, height: u32, force: bool) {
        let (w, h) = if width == 0 || height == 0 {
            if self.size.0 > 0 {
                self.size
            } else {
                CARD
            }
        } else {
            (width, height)
        };
        let rebuild = force
            || !self.configured
            || self.config.width != w
            || self.config.height != h;
        self.size = (w, h);
        self.config.width = w;
        self.config.height = h;
        if rebuild && !raven_gfx::configure_surface(&self.surface, &self.ctx, &mut self.config) {
            log::warn!("auth configure skipped (surface lost, no capabilities)");
            return;
        }
        self.configured = true;
        self.needs_redraw = true;
    }

    /// The helper rejected the password (or broke): keep the dialog up
    /// with the reason — the request itself stays held on a rejection.
    pub fn auth_failed(&mut self, error: String) {
        self.busy = false;
        self.error = Some(friendly_error(&error));
        self.field.clear();
        self.needs_redraw = true;
    }

    /// Flip the "checking…" state around a helper round-trip.
    pub fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
        self.needs_redraw = true;
    }

    /// Keys the dialog answers while it owns the keyboard.
    pub fn interact(&mut self, ui: &mut Ui) -> Action {
        if self.phase != Phase::Open || !self.configured || self.busy {
            return Action::None;
        }
        // Esc always cancels the request — never swallowed by the field.
        if ui.key_pressed(Key::Escape) {
            return Action::Cancel;
        }
        let rect = self.field_rect();
        let ev = self.field.interact(ui, rect);
        // Keyboard-only popup: the field holds focus for as long as the
        // dialog is up (a click-away must not strand the password box).
        if !self.field.focused() {
            ui.focus(FIELD_ID);
        }
        if ev == FieldEvent::Submitted && !self.field.text().is_empty() {
            return Action::Submit(self.field.text().to_owned());
        }
        Action::None
    }

    fn field_rect(&self) -> Rect {
        let (vw, vh) = (self.size.0 as f32, self.size.1 as f32);
        let y = (vh - FIELD_H) * 0.62;
        Rect::new(PAD, y, vw - PAD * 2.0, FIELD_H)
    }

    /// Compose the card: request context on top, the password field in
    /// the middle, status/error and key hints along the bottom.
    pub fn paint(&self, list: &mut DrawList, theme: &Theme) {
        if self.phase == Phase::Hidden || !self.configured {
            return;
        }
        let op = self.opacity;
        let (vw, vh) = (self.size.0 as f32, self.size.1 as f32);
        let s = self.scale;

        // The surface *is* the card: fill it edge to edge, no outer radius.
        let card = Rect::new(
            vw * 0.5 - vw * s * 0.5,
            vh * 0.5 - vh * s * 0.5,
            vw * s,
            vh * s,
        );
        list.fill_rect(card, fade(theme.background, op), 0.0);
        list.stroke_rect(card, fade(theme.border, op), 0.0, 1.0);
        if op <= 0.95 {
            return;
        }

        let fs = self.font_px;
        let fsm = self.font_small;
        let tw = vw - PAD * 2.0;
        let mut y = 24.0;

        let msg = ellipsize(&self.req.message, fs, tw);
        text::draw(list, &msg, PAD, y, fs, theme.text);
        y += fs + 10.0;
        let who = ellipsize(&who_line(&self.req), fsm, tw);
        text::draw(list, &who, PAD, y, fsm, theme.text_dim);
        y += fsm + 6.0;
        let action = ellipsize(&self.req.action_id, fsm, tw);
        text::draw(list, &action, PAD, y, fsm, theme.text_dim);

        let field = self.field_rect();
        self.field.paint(list, theme, field);

        let sy = field.y + field.h + 12.0;
        if self.busy {
            text::draw(list, "Checking password…", PAD, sy, fsm, theme.accent);
        } else if let Some(e) = &self.error {
            text::draw(list, e, PAD, sy, fsm, ERROR);
        }

        const HINTS: &str = "enter authenticate    esc cancel";
        let hw = text::width(HINTS, fsm);
        text::draw(list, HINTS, (vw - PAD - hw).max(PAD), vh - PAD - fsm, fsm, theme.text_dim);
    }

    fn prewarm(&mut self) {
        // Everything static the card can show — the first frame lands
        // without a one-frame glyph gap. Dynamic text (the request's own
        // message, typed bullets) is packed lazily and flushed per frame.
        let mut sample = String::from(
            "abcdefghijklmnopqrstuvwxyz \
             ABCDEFGHIJKLMNOPQRSTUVWXYZ 0123456789 \
             …—·•:/-_[](){}@'\"!?%+ \
             Password Checking password… Wrong password \
             enter authenticate    esc cancel \
             Authenticate as",
        );
        sample.push_str(&self.req.message);
        sample.push_str(&self.req.action_id);
        sample.push_str(&who_line(&self.req));
        text::prewarm(&mut self.ui_renderer, &sample, self.font_px);
        text::prewarm(&mut self.ui_renderer, &sample, self.font_small);
    }

    /// Present one frame; returns false if the surface was lost (caller reconfigures).
    pub fn draw(&mut self, cmds: &[raven_gfx::DrawCmd]) -> Result<(), wgpu::SurfaceError> {
        text::flush(&mut self.ui_renderer);
        let frame = self.surface.get_current_texture()?;
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("auth encoder"),
            });
        self.ui_renderer
            .render(&mut encoder, &view, self.size, cmds);
        self.ctx.queue.submit([encoder.finish()]);
        frame.present();
        Ok(())
    }

    pub fn on_frame(&mut self) {
        self.frame_pending = false;
        if self.phase == Phase::Flushing {
            self.unmap();
            return;
        }
        self.needs_redraw = true;
    }
}

/// Red for the error line (the themes carry no dedicated error color).
const ERROR: Color = Color::new(0.94, 0.33, 0.31, 1.0);

/// Who the request is for: the identity polkitd offered (root or an admin).
fn who_line(req: &AuthRequest) -> String {
    let who = req
        .identities
        .first()
        .map(|i| i.display.as_str())
        .unwrap_or("root");
    format!("Authenticate as {who}")
}

/// Helper failures are internal strings; show the user the short version.
fn friendly_error(e: &str) -> String {
    if e == PASSWORD_REJECTED {
        "Wrong password".to_string()
    } else if e.contains("no longer pending") {
        "The request is no longer pending".to_string()
    } else {
        e.to_string()
    }
}

/// Single line cut to `max_w` with a trailing ellipsis.
fn ellipsize(s: &str, px: f32, max_w: f32) -> String {
    if text::width(s, px) <= max_w {
        return s.to_string();
    }
    let mut out = String::new();
    for ch in s.chars() {
        if text::width(&format!("{out}{ch}…"), px) > max_w {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

fn fade(c: Color, opacity: f32) -> Color {
    c.with_alpha(c.a * opacity)
}
