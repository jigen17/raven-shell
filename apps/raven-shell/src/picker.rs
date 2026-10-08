//! Wallpaper picker: modal overlay layer surface styled after skwd-wall's
//! "Slices" layout — a horizontal strip of sheared slats around the center
//! card, search field below, arrow/wheel/hover/click selection, open/close
//! fade+scale animation.

use std::path::PathBuf;
use std::sync::Arc;

use raven_core::anim::Tween;
use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_gfx::{upload_rgba, DrawList, GfxContext, TextureId, UiRenderer};
use raven_providers::WallpaperItem;
use raven_services::WallpaperService;
use raven_ui::{text, FieldEvent, Key, TextInput, Theme, Ui};
use smithay_client_toolkit::shell::wlr_layer::LayerSurface;
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::Connection;

const SEARCH_ID: u64 = 1;
const WHEEL_STEP: f32 = 10.0;
const LERP_SPEED: f32 = 14.0;

pub enum Action {
    None,
    Close,
    Apply(PathBuf),
}

/// Strip geometry, small-screen first (skwd-wall's ≤1600 preset).
#[derive(Clone, Copy)]
struct Params {
    h: f32,
    w: f32,
    expanded: f32,
    visible: usize,
    skew: f32,
    radius: f32,
}

fn params(vw: f32) -> Params {
    if vw <= 1600.0 {
        Params {
            h: 360.0,
            w: 90.0,
            expanded: 600.0,
            visible: 8,
            skew: 25.0,
            radius: 16.0,
        }
    } else {
        Params {
            h: 520.0,
            w: 135.0,
            expanded: 924.0,
            visible: 12,
            skew: 35.0,
            radius: 16.0,
        }
    }
}

#[derive(Clone, Copy)]
struct SliceGeom {
    p: Params,
    strip_y: f32,
    x0: f32,
    panel: Rect,
    field: Rect,
}

impl SliceGeom {
    /// Target left edge of card `i` when `sel` is the expanded center.
    /// Neighbors interlock: each card's bounding box overlaps the previous
    /// one by exactly `skew`, so the sheared edges tile with no gap.
    fn target_x(&self, i: usize, sel: usize) -> f32 {
        let stride = (self.p.w - self.p.skew).max(1.0);
        if i == sel {
            self.x0
        } else if i > sel {
            self.x0 + self.p.expanded - self.p.skew + (i - sel - 1) as f32 * stride
        } else {
            self.x0 + self.p.skew - self.p.w - (sel - i - 1) as f32 * stride
        }
    }

    fn target_w(&self, i: usize, sel: usize) -> f32 {
        if i == sel {
            self.p.expanded
        } else {
            self.p.w
        }
    }

    fn card(&self, x: f32, w: f32) -> Rect {
        Rect::new(x, self.strip_y, w, self.p.h)
    }
}

struct Thumb {
    tex: TextureId,
    aspect: f32,
}

/// Thumbnail lifecycle: `Pending` slots are submitted to the decode workers,
/// `Loading` ones are in flight off-thread, `Ready` ones can be painted.
enum ThumbSlot {
    Pending,
    Loading,
    Failed,
    Ready(Thumb),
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

pub struct Picker {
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
    items: Vec<WallpaperItem>,
    thumbs: Vec<ThumbSlot>,
    /// Generation counter from the shell: results from a previous picker
    /// instance (recreated after a compositor close) are dropped.
    pub gen: u32,
    current: PathBuf,
    /// Filtered item indices (search), selected position, animated card
    /// x positions and widths (one per `vis` slot).
    vis: Vec<usize>,
    sel: usize,
    x_pos: Vec<f32>,
    w_pos: Vec<f32>,
    query: String,
    hover: Option<usize>,
    wheel_acc: f32,
    field: TextInput,
    font_px: f32,
    font: &'static str,
    pub frame_pending: bool,
    pub needs_redraw: bool,
    flush_wait: f32,
}

impl Picker {
    /// Build the surface wrapper, GPU pipeline and thumbnails for `layer`.
    /// The wgpu surface starts at 1×1 until the first configure arrives.
    pub fn create(
        conn: &Connection,
        layer: LayerSurface,
        service: &WallpaperService,
    ) -> Result<Self, String> {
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
            "picker surface: alpha_mode={:?} format={:?} caps alpha={:?} formats={:?}",
            config.alpha_mode,
            config.format,
            caps.alpha_modes,
            caps.formats
        );
        let ui_renderer = UiRenderer::new(ctx.clone(), format);

        let mut items = service.provider().list();
        items.sort_by_key(|item| item.name.to_lowercase());
        // Thumbnails decode on worker threads; `take_pending_thumb` hands out
        // work and `on_thumb` receives results, so opening never blocks.
        let thumbs = items.iter().map(|_| ThumbSlot::Pending).collect();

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
            scale: 0.94,
            items,
            thumbs,
            gen: 0,
            current: service.config().wallpaper.clone(),
            vis: Vec::new(),
            sel: 0,
            x_pos: Vec::new(),
            w_pos: Vec::new(),
            query: String::new(),
            hover: None,
            wheel_acc: 0.0,
            field: TextInput::new(SEARCH_ID).placeholder("Search wallpapers"),
            font_px: Theme::dark().font_size,
            font: Theme::dark().font,
            frame_pending: false,
            needs_redraw: false,
            flush_wait: 0.0,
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

    /// How many thumbnail decodes are in flight on workers right now.
    pub fn loading_count(&self) -> usize {
        self.thumbs
            .iter()
            .filter(|s| matches!(s, ThumbSlot::Loading))
            .count()
    }

    /// Claim the next thumbnail decode: visible cards first (nearest to the
    /// selection), then everything else by distance from the strip, so the
    /// cards on screen fill in before the tails. Marks the slot `Loading`
    /// and returns its index and path for [`crate::jobs::Job::Thumbnail`].
    pub fn take_pending_thumb(&mut self) -> Option<(usize, PathBuf)> {
        let anchor = self.vis.get(self.sel).copied().unwrap_or(0);
        let mut best: Option<((u8, i64), usize)> = None;
        for (i, slot) in self.thumbs.iter().enumerate() {
            if !matches!(slot, ThumbSlot::Pending) {
                continue;
            }
            let rank = match self.vis.iter().position(|&v| v == i) {
                Some(p) => (0, (p as i64 - self.sel as i64).abs()),
                None => (1, (i as i64 - anchor as i64).abs()),
            };
            if best.is_none_or(|(b, _)| rank < b) {
                best = Some((rank, i));
            }
        }
        let idx = best?.1;
        self.thumbs[idx] = ThumbSlot::Loading;
        Some((idx, self.items[idx].path.clone()))
    }

    /// Apply a finished thumbnail decode (main thread: GPU upload only).
    pub fn on_thumb(&mut self, idx: usize, result: Result<raven_decode::DecodedImage, String>) {
        if idx >= self.thumbs.len() {
            return;
        }
        let slot = match result {
            Ok(img) => {
                let aspect = img.aspect();
                let ctx = Arc::clone(&self.ctx);
                match upload_rgba(&ctx, &img, "picker thumb") {
                    Ok((view, _)) => ThumbSlot::Ready(Thumb {
                        tex: self.ui_renderer.register_texture(&view),
                        aspect,
                    }),
                    Err(e) => {
                        log::warn!("thumb upload {}: {e}", self.items[idx].path.display());
                        ThumbSlot::Failed
                    }
                }
            }
            Err(_) => ThumbSlot::Failed,
        };
        self.thumbs[idx] = slot;
        self.needs_redraw = true;
    }

    /// Begin (or reverse back into) the open animation.
    pub fn open(&mut self, ui: &mut Ui) {
        log::info!("picker open() state=reset");
        self.field.clear();
        ui.blur();
        self.query.clear();
        self.wheel_acc = 0.0;
        let keep = self
            .items
            .iter()
            .position(|it| it.path == self.current);
        self.rebuild_vis(keep);
        text::prewarm(
            &mut self.ui_renderer,
            "Search wallpapers",
            self.font_px,
            self.font,
            text::Weight::Regular,
        );
        self.phase = Phase::Opening;
        self.tween = Tween::new(0.0, 1.0, 0.16);
        self.needs_redraw = true;
    }

    /// Adopt the shell's theme: the font size drives the search field
    /// (colors flow in through `paint`'s argument); redraw when on screen.
    pub fn apply_theme(&mut self, theme: &Theme) {
        if self.font_px != theme.font_size || self.font != theme.font {
            self.font_px = theme.font_size;
            self.font = theme.font;
            text::prewarm(
                &mut self.ui_renderer,
                "Search wallpapers",
                self.font_px,
                self.font,
                text::Weight::Regular,
            );
        }
        if self.is_visible() {
            self.needs_redraw = true;
        }
    }

    /// Fade out, then flush the last present's frame callback before unmapping.
    pub fn request_close(&mut self) {
        log::info!("picker request_close");
        if matches!(self.phase, Phase::Opening | Phase::Open) {
            self.phase = Phase::Closing;
            self.tween = Tween::new(0.0, 1.0, 0.13);
            self.needs_redraw = true;
        }
    }

    pub fn advance(&mut self, dt: f32) {
        if self.is_visible() && !self.vis.is_empty() && self.x_pos.len() == self.vis.len() {
            self.animate_slices(dt);
        }
        match self.phase {
            Phase::Opening => {
                self.opacity = self.tween.advance(dt);
                self.scale = 0.94 + 0.06 * self.opacity;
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
                    log::warn!("picker frame flush timed out, unmapping anyway");
                    self.unmap();
                }
            }
            Phase::Open | Phase::Hidden => {}
        }
    }

    /// Ease card x/width toward their layout targets; keeps redrawing while
    /// anything is still moving.
    fn animate_slices(&mut self, dt: f32) {
        let g = self.geom();
        let k = 1.0 - (-dt * LERP_SPEED).exp();
        let mut moving = false;
        for i in 0..self.vis.len() {
            let tx = g.target_x(i, self.sel);
            let tw = g.target_w(i, self.sel);
            let dx = tx - self.x_pos[i];
            let dw = tw - self.w_pos[i];
            if dx.abs() > 0.4 {
                self.x_pos[i] += dx * k;
                moving = true;
            } else {
                self.x_pos[i] = tx;
            }
            if dw.abs() > 0.4 {
                self.w_pos[i] += dw * k;
                moving = true;
            } else {
                self.w_pos[i] = tw;
            }
        }
        if moving {
            self.needs_redraw = true;
        }
    }

    fn unmap(&mut self) {
        log::info!("picker unmap");
        let surface = self.layer.wl_surface();
        surface.attach(None, 0, 0);
        surface.commit();
        self.phase = Phase::Hidden;
        self.opacity = 0.0;
        self.frame_pending = false;
        self.needs_redraw = false;
        self.configured = false;
        self.hover = None;
    }

    pub fn configure(&mut self, width: u32, height: u32, fallback: (u32, u32), force: bool) {
        let (fw, fh) = if fallback.0 > 0 && fallback.1 > 0 {
            fallback
        } else {
            (1920, 1080)
        };
        let (w, h) = if width == 0 || height == 0 {
            if self.size.0 == 0 {
                (fw, fh)
            } else {
                self.size
            }
        } else {
            (width, height)
        };
        let new_w = w.max(1);
        let new_h = h.max(1);
        let rebuild = force
            || !self.configured
            || self.config.width != new_w
            || self.config.height != new_h;
        self.size = (w, h);
        self.config.width = new_w;
        self.config.height = new_h;
        if rebuild {
            log::info!("picker surface configure {new_w}x{new_h} (force={force})");
            if !raven_gfx::configure_surface(&self.surface, &self.ctx, &mut self.config) {
                log::warn!("picker configure skipped (surface lost, no capabilities)");
                return;
            }
        }
        self.configured = true;
        if !self.vis.is_empty() {
            let g = self.geom();
            self.x_pos = (0..self.vis.len()).map(|i| g.target_x(i, self.sel)).collect();
            self.w_pos = (0..self.vis.len()).map(|i| g.target_w(i, self.sel)).collect();
        }
        self.needs_redraw = true;
    }

    fn geom(&self) -> SliceGeom {
        let vw = self.size.0 as f32;
        let vh = self.size.1 as f32;
        let p = params(vw);
        let strip_y = vh * 0.5 - 30.0 - p.h * 0.5;
        let x0 = vw * 0.5 - p.expanded * 0.5;
        let panel_w = (640.0f32).min((vw - 60.0).max(240.0));
        let panel_h = 110.0;
        let panel = Rect::new((vw - panel_w) * 0.5, vh - panel_h - 24.0, panel_w, panel_h);
        let field_h = 46.0;
        let field = Rect::new(
            panel.x + 18.0,
            panel.y + (panel.h - field_h) * 0.5,
            panel.w - 36.0,
            field_h,
        );
        SliceGeom {
            p,
            strip_y,
            x0,
            panel,
            field,
        }
    }

    /// Rebuild the filtered index list, keeping the previously selected
    /// item when it survives the filter; snap positions to their targets.
    fn rebuild_vis(&mut self, keep_item: Option<usize>) {
        let q = self.query.to_lowercase();
        self.vis = if q.is_empty() {
            (0..self.items.len()).collect()
        } else {
            self.items
                .iter()
                .enumerate()
                .filter(|(_, it)| it.name.to_lowercase().contains(&q))
                .map(|(i, _)| i)
                .collect()
        };
        let fallback = keep_item
            .and_then(|item| self.vis.iter().position(|&i| i == item))
            .unwrap_or(0);
        self.sel = fallback.min(self.vis.len().saturating_sub(1));
        self.hover = None;
        let g = self.geom();
        self.x_pos = (0..self.vis.len()).map(|i| g.target_x(i, self.sel)).collect();
        self.w_pos = (0..self.vis.len()).map(|i| g.target_w(i, self.sel)).collect();
    }

    pub fn interact(&mut self, ui: &mut Ui) -> Action {
        if self.phase != Phase::Open || !self.configured {
            return Action::None;
        }

        let g = self.geom();
        let focus_before = self.field.focused();
        let hover_before = self.hover;
        let field_focused = ui.is_focused(SEARCH_ID);
        if !field_focused && ui.keys().iter().any(|k| matches!(k, Key::Char(_))) {
            ui.focus(SEARCH_ID);
            log::info!("picker type-to-focus");
        }
        let field_ev = self.field.interact(ui, g.field);
        if self.field.focused() != focus_before {
            self.needs_redraw = true;
        }
        if field_ev != FieldEvent::None {
            log::info!("picker field ev={field_ev:?}");
        }
        if ui.key_pressed(Key::Escape) && field_ev != FieldEvent::Blurred {
            log::info!("picker interact action=Close (escape)");
            return Action::Close;
        }

        if self.field.text() != self.query {
            let keep = self.vis.get(self.sel).copied();
            self.query = self.field.text().to_owned();
            self.rebuild_vis(keep);
            log::info!(
                "picker query -> {:?} vis={} sel={}",
                self.query,
                self.vis.len(),
                self.sel
            );
            self.needs_redraw = true;
        }

        if !self.vis.is_empty() {
            let focused = ui.is_focused(SEARCH_ID);
            let n = self.vis.len() as i64;
            let before = self.sel;
            if ui.key_pressed(Key::Home) && !focused {
                self.sel = 0;
            } else if ui.key_pressed(Key::End) && !focused {
                self.sel = (n - 1) as usize;
            } else {
                let step = if ui.key_pressed(Key::ArrowDown) || ui.key_pressed(Key::PageDown) {
                    1
                } else if ui.key_pressed(Key::ArrowUp) || ui.key_pressed(Key::PageUp) {
                    -1
                } else if !focused && ui.key_pressed(Key::ArrowRight) {
                    1
                } else if !focused && ui.key_pressed(Key::ArrowLeft) {
                    -1
                } else {
                    0
                };
                if step != 0 {
                    self.sel = (((self.sel as i64 + step) % n + n) % n) as usize;
                }
            }
            if self.sel != before {
                log::info!(
                    "picker sel -> {} item={}",
                    self.sel,
                    self.vis.get(self.sel).copied().unwrap_or(usize::MAX)
                );
                self.needs_redraw = true;
            }
        }

        if ui.scroll.abs() > 0.01 && !self.vis.is_empty() {
            self.wheel_acc += ui.scroll;
            let mut step = 0i64;
            while self.wheel_acc >= WHEEL_STEP {
                self.wheel_acc -= WHEEL_STEP;
                step += 1;
            }
            while self.wheel_acc <= -WHEEL_STEP {
                self.wheel_acc += WHEEL_STEP;
                step -= 1;
            }
            if step != 0 {
                let n = self.vis.len() as i64;
                self.sel = (((self.sel as i64 + step) % n + n) % n) as usize;
                self.needs_redraw = true;
            }
        }

        self.hover = None;
        if !self.vis.is_empty() && self.x_pos.len() == self.vis.len() {
            for i in 0..self.vis.len() {
                if i.abs_diff(self.sel) >= g.p.visible {
                    continue;
                }
                let card = g.card(self.x_pos[i], self.w_pos[i]);
                if card.contains(ui.pointer) {
                    self.hover = Some(i);
                    break;
                }
            }
        }
        if self.hover != hover_before {
            self.needs_redraw = true;
        }

        if ui.pressed() && !g.panel.contains(ui.pointer) && self.hover.is_none() {
            log::info!("picker interact action=Close (outside click)");
            return Action::Close;
        }

        if let Some(i) = self.hover {
            let card = g.card(self.x_pos[i], self.w_pos[i]);
            let id = 5_000_000 + i as u64;
            ui.capture(id, card);
            if ui.click(id, card) {
                if i == self.sel {
                    if let Some(&item) = self.vis.get(i) {
                        return Action::Apply(self.items[item].path.clone());
                    }
                } else {
                    self.sel = i;
                    self.needs_redraw = true;
                }
            }
        }

        if ui.key_pressed(Key::Enter) || field_ev == FieldEvent::Submitted {
            if let Some(&item) = self.vis.get(self.sel) {
                log::info!("picker interact action=Apply item={item}");
                return Action::Apply(self.items[item].path.clone());
            }
        }
        Action::None
    }

    pub fn paint(&self, list: &mut DrawList, theme: &Theme) {
        if self.phase == Phase::Hidden || !self.configured {
            return;
        }
        let op = self.opacity;
        let (vw, vh) = (self.size.0 as f32, self.size.1 as f32);
        let g = self.geom();

        list.fill_rect(
            Rect::new(0.0, 0.0, vw, vh),
            Color::new(0.0, 0.0, 0.0, 0.35 * op),
            0.0,
        );

        if !self.vis.is_empty() && self.x_pos.len() == self.vis.len() {
            let shear = g.p.skew;
            let s = self.scale;
            let cx = vw * 0.5;
            let strip_cy = g.strip_y + g.p.h * 0.5;
            list.set_scissor(Some(
                Rect::new(0.0, g.strip_y - 6.0, vw, g.p.h + 12.0).to_px(),
            ));
            for i in 0..self.vis.len() {
                if i.abs_diff(self.sel) >= g.p.visible {
                    continue;
                }
                let x = self.x_pos[i];
                let cw = self.w_pos[i];
                if x + cw + shear < -10.0 || x - shear > vw + 10.0 {
                    continue;
                }
                let item = self.vis[i];
                let hovered = self.hover == Some(i);
                let expanded = i == self.sel;
                let card = Rect::new(
                    cx + (x - cx) * s,
                    strip_cy - g.p.h * s * 0.5,
                    cw * s,
                    g.p.h * s,
                );
                list.fill_rect_shear(card, fade(theme.surface, op), g.p.radius, shear);
                if let ThumbSlot::Ready(t) = &self.thumbs[item] {
                    let uv = cover_uv(t.aspect, card.w, card.h);
                    list.quad_shear(t.tex, card, uv, Color::WHITE.with_alpha(op), shear);
                }
                if !expanded {
                    let dim = if hovered { 0.15 } else { 0.4 };
                    list.fill_rect_shear(
                        card,
                        Color::new(0.0, 0.0, 0.0, dim * op),
                        g.p.radius,
                        shear,
                    );
                }
                let (bw, bc) = if expanded {
                    (2.5, theme.accent)
                } else if hovered {
                    (2.0, theme.accent.with_alpha(0.4))
                } else {
                    (1.0, Color::new(0.0, 0.0, 0.0, 0.6))
                };
                list.stroke_rect_shear(card, fade(bc, op), g.p.radius, bw, shear);
            }
            list.set_scissor(None);
        }

        let center = g.panel.center();
        let pw = g.panel.w * self.scale;
        let ph = g.panel.h * self.scale;
        let panel = Rect::new(center.x - pw * 0.5, center.y - ph * 0.5, pw, ph);
        // Flat styles (Nothing) ask for no shadow at all.
        let shadow = theme.shadow_opt().map(|mut s| {
            s.color = fade(s.color, op);
            s
        });
        list.panel(
            panel,
            fade(theme.background.with_alpha(0.94), op),
            theme.radius,
            1.0,
            fade(theme.border, op),
            shadow,
        );
        if op > 0.95 {
            self.field.paint(list, theme, g.field);
        }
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
                label: Some("picker encoder"),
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
