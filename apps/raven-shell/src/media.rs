//! Now-playing popup: a centered layer-surface card with album art, track
//! info, a progress bar and key-driven transport controls (MPRIS). The
//! lifecycle mirrors the picker's — own surface and GPU renderer, fade in
//! and out, flush the last present's frame callback before unmapping —
//! while the player state itself lives in the shell, polled from the
//! session bus on the tick.
//!
//! v1 painted the card full-bleed opaque while the shell's alpha path had
//! the "transparent pixels paint black" bug — fixed by preferring the
//! premultiplied composite mode in `configure_surface`, so the card now
//! carries the preset's radius and vibrancy like the other panels. Pointer
//! input is still skipped: the popup is small, so surface-local coordinates
//! aren't screen coordinates, and everything runs from the keyboard plus
//! `raven media`.

use std::sync::Arc;

use raven_core::anim::Tween;
use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_decode::DecodedImage;
use raven_gfx::{upload_rgba, DrawList, GfxContext, TextureId, UiRenderer};
use raven_services::dbus::mpris::PlayerInfo;
use raven_ui::{text, Key, ProgressBar, Style, Theme, Ui};
use smithay_client_toolkit::shell::wlr_layer::LayerSurface;
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::Connection;

/// Card size in logical px — the shell asks the compositor for exactly this.
pub const CARD: (u32, u32) = (740, 240);

/// Glyphs the static chrome uses (hints, status, times, sample track line),
/// prewarmed at both theme sizes so the first frame has an atlas.
const PREWARM: &str = "abcdefghijklmnopqrstuvwxyz \
ABCDEFGHIJKLMNOPQRSTUVWXYZ 0123456789:/·-[]() Player track album";

pub enum Action {
    None,
    Close,
    Toggle,
    Next,
    Previous,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Hidden,
    Opening,
    Open,
    Closing,
    /// Waiting for the compositor to answer a frame callback after the last
    /// present, so the null-unmap cannot strand an unanswered callback that
    /// would wedge the GPU's next acquire forever.
    Flushing,
}

struct ArtTex {
    tex: TextureId,
    aspect: f32,
    key: u64,
}

pub struct MediaPanel {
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
    font: &'static str,
    pub frame_pending: bool,
    pub needs_redraw: bool,
    flush_wait: f32,
    art: Option<ArtTex>,
}

impl MediaPanel {
    /// Build the surface wrapper and GPU pipeline for `layer`. The wgpu
    /// surface starts at 1×1 until the first configure arrives.
    pub fn create(conn: &Connection, layer: LayerSurface) -> Result<Self, String> {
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
        log::info!(
            "media surface: alpha_mode={:?} format={:?}",
            config.alpha_mode,
            config.format
        );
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
            font: theme.font,
            frame_pending: false,
            needs_redraw: false,
            flush_wait: 0.0,
            art: None,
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

    /// Begin (or replay) the open animation.
    pub fn open(&mut self) {
        log::info!("media open()");
        self.phase = Phase::Opening;
        self.tween = Tween::new(0.0, 1.0, 0.16);
        self.prewarm();
        self.needs_redraw = true;
    }

    /// Adopt the shell's theme; redraw when on screen.
    pub fn apply_theme(&mut self, theme: &Theme) {
        if self.font_px != theme.font_size
            || self.font_small != theme.font_size_small
            || self.font != theme.font
        {
            self.font_px = theme.font_size;
            self.font_small = theme.font_size_small;
            self.font = theme.font;
            self.prewarm();
        }
        if self.is_visible() {
            self.needs_redraw = true;
        }
    }

    /// Fade out, then flush the last present's frame callback before unmapping.
    pub fn request_close(&mut self) {
        log::info!("media request_close");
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
                    log::warn!("media frame flush timed out, unmapping anyway");
                    self.unmap();
                }
            }
            Phase::Open | Phase::Hidden => {}
        }
    }

    fn unmap(&mut self) {
        log::info!("media unmap");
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
    /// (or if a compositor answers 0×0 forever) our own request is the
    /// sensible guess, unlike the picker which falls back to the output.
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
        if rebuild {
            log::info!("media surface configure {w}x{h} (force={force})");
            if !raven_gfx::configure_surface(&self.surface, &self.ctx, &mut self.config) {
                log::warn!("media configure skipped (surface lost, no capabilities)");
                return;
            }
        }
        self.configured = true;
        self.needs_redraw = true;
    }

    /// Drop the current cover unless it already is `key` — called on every
    /// state change so a track switch clears the old art while the new
    /// one decodes.
    pub fn expect_art(&mut self, key: u64) {
        if self.art.as_ref().is_some_and(|a| a.key == key) {
            return;
        }
        if let Some(old) = self.art.take() {
            self.ui_renderer.unregister_texture(old.tex);
            if self.is_visible() {
                self.needs_redraw = true;
            }
        }
    }

    /// Adopt a decoded cover for `key` (main thread: GPU upload only).
    pub fn sync_art(&mut self, key: u64, img: &DecodedImage) {
        if self.art.as_ref().is_some_and(|a| a.key == key) {
            return;
        }
        let aspect = img.aspect();
        match upload_rgba(&self.ctx, img, "media art") {
            Ok((view, _)) => {
                if let Some(old) = self.art.take() {
                    self.ui_renderer.unregister_texture(old.tex);
                }
                self.art = Some(ArtTex {
                    tex: self.ui_renderer.register_texture(&view),
                    aspect,
                    key,
                });
                log::info!("media art ready (key={key:016x})");
                if self.is_visible() {
                    self.needs_redraw = true;
                }
            }
            Err(e) => log::warn!("media art upload: {e}"),
        }
    }

    /// Keys the card answers while it owns the keyboard.
    pub fn interact(&mut self, ui: &mut Ui) -> Action {
        if self.phase != Phase::Open || !self.configured {
            return Action::None;
        }
        if ui.key_pressed(Key::Escape) {
            return Action::Close;
        }
        if ui.key_pressed(Key::Space) {
            return Action::Toggle;
        }
        if ui.key_pressed(Key::ArrowRight) || ui.key_pressed(Key::Char('n')) {
            return Action::Next;
        }
        if ui.key_pressed(Key::ArrowLeft) || ui.key_pressed(Key::Char('p')) {
            return Action::Previous;
        }
        Action::None
    }

    /// Compose the card. Content appears at full opacity (the fade only
    /// moves the backdrop, like the picker's search panel).
    pub fn paint(&self, list: &mut DrawList, theme: &Theme, player: Option<&PlayerInfo>) {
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
        list.fill_rect(card, fade(theme.background.with_alpha(0.94), op), theme.radius);
        list.stroke_rect(card, fade(theme.border, op), theme.radius, 1.0);

        if op <= 0.95 {
            return;
        }
        let Some(p) = player else {
            self.draw_empty(list, theme);
            return;
        };
        let style = theme.style;

        let pad = 24.0;
        let art_side = (vh - pad * 2.0).min(240.0);
        let art = Rect::new(pad, pad, art_side, art_side);
        // corner treatment per style: M3 squircle, Nothing sharp, One UI round
        let art_r = match style {
            Style::Material => 20.0,
            Style::Nothing => 0.0,
            Style::OneUi => 26.0,
            Style::MacOs => 10.0,
            Style::Rams => 4.0,
            Style::Default => theme.radius_small,
        };
        match &self.art {
            Some(a) => {
                let uv = cover_uv(a.aspect, art.w, art.h);
                list.quad(a.tex, art, uv, Color::WHITE);
            }
            None => {
                // no cover (yet): a music note reads as "nothing to show",
                // where a bare dark box looks like a rendering failure
                list.fill_rect(art, theme.surface, art_r);
                let note = "\u{266A}";
                let px = art.w * 0.42;
                let nw = text::width(note, px, theme.font, text::Weight::Regular);
                text::draw(
                    list,
                    note,
                    art.x + (art.w - nw) * 0.5,
                    art.y + (art.h - px) * 0.55,
                    px,
                    theme.text_dim,
                    theme.font,
                    text::Weight::Regular,
                );
            }
        }
        list.stroke_rect(art, theme.border, art_r, 1.0);

        let tx = art.x + art.w + 28.0;
        let tw = (vw - tx - pad).max(80.0);
        let fs = self.font_px;
        let fsm = self.font_small;

        let mut y = pad + 4.0;
        text::draw(
            list,
            &theme.caps(&p.identity),
            tx,
            y,
            fsm,
            theme.text_dim,
            theme.font,
            text::Weight::Regular,
        );
        y += fsm + 10.0;
        let title = if p.title.is_empty() {
            "Unknown track"
        } else {
            p.title.as_str()
        };
        text::draw(
            list,
            &theme.caps(title),
            tx,
            y,
            fs,
            theme.text,
            theme.font,
            text::Weight::Regular,
        );
        y += fs + 8.0;
        let sub = subtitle(p);
        if !sub.is_empty() {
            text::draw(
                list,
                &theme.caps(&sub),
                tx,
                y,
                fsm,
                theme.text_dim,
                theme.font,
                text::Weight::Regular,
            );
        }

        let value = if p.length_us > 0 {
            (p.position_us as f32 / p.length_us as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        match style {
            // Nothing trades the bar for a dot-matrix row (filled = played)
            Style::Nothing => dot_progress(list, theme, Rect::new(tx, 144.0, tw, 10.0), value),
            _ => {
                let (bar_h, rect_h) = match style {
                    Style::Material => (10.0, 10.0),
                    Style::OneUi => (12.0, 12.0),
                    _ => (6.0, 8.0),
                };
                let mut bar = ProgressBar::new(value);
                bar.height = bar_h;
                bar.paint(list, theme, Rect::new(tx, 144.0, tw, rect_h));
            }
        }
        text::draw(
            list,
            &format!("{} / {}", fmt_us(p.position_us), fmt_us(p.length_us)),
            tx,
            160.0,
            fsm,
            theme.text_dim,
            theme.font,
            text::Weight::Regular,
        );

        let bottom = vh - pad - fsm;
        let playing = p.status == "Playing";
        let status = theme.caps(&p.status);
        let status_color = if playing { theme.accent } else { theme.text_dim };
        if matches!(style, Style::Material | Style::OneUi) {
            // M3 / One UI status chip: a pill behind the status word
            let sw = text::width(&status, fsm, theme.font, text::Weight::Regular);
            let ch = fsm + 14.0;
            let bg = if playing {
                fade(theme.accent, 0.16)
            } else {
                theme.surface_active
            };
            list.fill_rect(Rect::new(tx - 10.0, bottom - 7.0, sw + 22.0, ch), bg, ch * 0.5);
        }
        text::draw(
            list,
            &status,
            tx,
            bottom,
            fsm,
            status_color,
            theme.font,
            text::Weight::Regular,
        );
        const HINTS: &str = "space play/pause    n next    p prev    esc close";
        let hints = theme.caps(HINTS);
        let hw = text::width(&hints, fsm, theme.font, text::Weight::Regular);
        text::draw(
            list,
            &hints,
            (vw - pad - hw).max(tx),
            bottom,
            fsm,
            theme.text_dim,
            theme.font,
            text::Weight::Regular,
        );
    }

    fn draw_empty(&self, list: &mut DrawList, theme: &Theme) {
        let (vw, vh) = (self.size.0 as f32, self.size.1 as f32);
        let msg = theme.caps("No MPRIS player on the session bus");
        let w = text::width(&msg, self.font_px, theme.font, text::Weight::Regular);
        text::draw(
            list,
            &msg,
            (vw - w) * 0.5,
            vh * 0.5 - self.font_px - 8.0,
            self.font_px,
            theme.text_dim,
            theme.font,
            text::Weight::Regular,
        );
        let hint = theme.caps("start a player (vlc, mpv, spotify) and it shows up here");
        let hw = text::width(&hint, self.font_small, theme.font, text::Weight::Regular);
        text::draw(
            list,
            &hint,
            (vw - hw) * 0.5,
            vh * 0.5 + 8.0,
            self.font_small,
            theme.text_dim,
            theme.font,
            text::Weight::Regular,
        );
    }

    fn prewarm(&mut self) {
        text::prewarm(&mut self.ui_renderer, PREWARM, self.font_px, self.font, text::Weight::Regular);
        text::prewarm(&mut self.ui_renderer, PREWARM, self.font_small, self.font, text::Weight::Regular);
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
                label: Some("media encoder"),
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

/// "Artist, Artist — Album", skipping whichever half is missing.
fn subtitle(p: &PlayerInfo) -> String {
    let artists = p.artists.join(", ");
    match (artists.is_empty(), p.album.is_empty()) {
        (false, false) => format!("{artists} — {}", p.album),
        (false, true) => artists,
        (true, false) => p.album.clone(),
        (true, true) => String::new(),
    }
}

/// Nothing OS progress: a dot-matrix row (filled = played) instead of a bar.
fn dot_progress(list: &mut DrawList, theme: &Theme, rect: Rect, value: f32) {
    let d = (rect.h - 2.0).min(8.0);
    let step = 14.0;
    let count = ((rect.w / step).floor() as usize).max(1);
    let filled = (value * count as f32).round() as usize;
    let y = rect.y + (rect.h - d) * 0.5;
    for i in 0..count {
        let x = rect.x + i as f32 * step;
        let c = if i < filled { theme.text } else { theme.surface_active };
        list.fill_rect(Rect::new(x, y, d, d), c, d * 0.5);
    }
}

/// Microseconds to `m:ss` (guards negatives and absurd player values).
fn fmt_us(us: i64) -> String {
    let s = us.max(0) / 1_000_000;
    format!("{}:{:02}", s / 60, s % 60)
}

fn fade(c: Color, opacity: f32) -> Color {
    c.with_alpha(c.a * opacity)
}

/// UV window that fills the destination box by cropping the source
/// (center-crop, like `background-size: cover`).
fn cover_uv(aspect: f32, dw: f32, dh: f32) -> [f32; 4] {
    let da = dw / dh.max(1.0);
    if da > aspect {
        let dv = (1.0 - aspect / da) * 0.5;
        [0.0, dv, 1.0, 1.0 - dv]
    } else {
        let du = (1.0 - da / aspect) * 0.5;
        [du, 0.0, 1.0 - du, 1.0]
    }
}
