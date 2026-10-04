//! Wallpaper picker: modal overlay layer surface with a scrollable thumbnail
//! grid, open/close fade+scale animation, and click/Esc dismissal.

use std::path::PathBuf;
use std::sync::Arc;

use raven_core::anim::Tween;
use raven_core::color::Color;
use raven_core::geometry::{Insets, Rect};
use raven_gfx::{upload_rgba, DrawList, GfxContext, TextureId, UiRenderer};
use raven_providers::WallpaperItem;
use raven_services::WallpaperService;
use raven_ui::{Key, List, Theme, Ui};
use smithay_client_toolkit::shell::wlr_layer::LayerSurface;
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::Connection;

pub enum Action {
    None,
    Close,
    Apply(PathBuf),
}

#[derive(Clone, Copy)]
struct Geom {
    panel: Rect,
    inner: Rect,
    cell_w: f32,
    cell_h: f32,
    gap: f32,
    cols: usize,
    rows: usize,
}

impl Geom {
    fn content_h(&self) -> f32 {
        if self.rows == 0 {
            0.0
        } else {
            self.rows as f32 * (self.cell_h + self.gap) - self.gap
        }
    }

    fn cell(&self, idx: usize, scroll: f32) -> Rect {
        let col = idx % self.cols;
        let row = idx / self.cols;
        Rect::new(
            self.inner.x + col as f32 * (self.cell_w + self.gap),
            self.inner.y + row as f32 * (self.cell_h + self.gap) - scroll,
            self.cell_w,
            self.cell_h,
        )
    }
}

struct Thumb {
    tex: TextureId,
    aspect: f32,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Hidden,
    Opening,
    Open,
    Closing,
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
    thumbs: Vec<Option<Thumb>>,
    thumb_cursor: usize,
    current: PathBuf,
    list: List,
    hover: Option<usize>,
    pub frame_pending: bool,
    pub needs_redraw: bool,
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
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: 1,
            height: 1,
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&ctx.device, &config);
        let ui_renderer = UiRenderer::new(ctx.clone(), format);

        let mut items = service.provider().list();
        items.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        // Thumbnails decode/upload incrementally in `pump_thumbs` so opening
        // the picker never blocks the shell for seconds.
        let thumbs = items.iter().map(|_| None).collect();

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
            thumb_cursor: 0,
            current: service.config().wallpaper.clone(),
            list: List::new(77),
            hover: None,
            frame_pending: false,
            needs_redraw: false,
        })
    }

    pub fn is_visible(&self) -> bool {
        self.phase != Phase::Hidden
    }

    pub fn is_animating(&self) -> bool {
        matches!(self.phase, Phase::Opening | Phase::Closing)
    }

    /// True while some thumbnails still need decoding.
    pub fn thumbs_pending(&self) -> bool {
        self.thumb_cursor < self.items.len()
    }

    /// Decode and upload thumbnails until `budget_ms` is spent; returns how
    /// many were loaded. Call once per frame so the shell stays responsive.
    pub fn pump_thumbs(&mut self, budget_ms: f32) -> usize {
        let start = std::time::Instant::now();
        let mut loaded = 0;
        while self.thumb_cursor < self.items.len() {
            let idx = self.thumb_cursor;
            self.thumb_cursor += 1;
            let path = self.items[idx].path.clone();
            self.thumbs[idx] = match raven_decode::thumbnail_path(&path, 320) {
                Ok(img) => {
                    let aspect = img.aspect();
                    let ctx = Arc::clone(&self.ctx);
                    match upload_rgba(&ctx, &img, "picker thumb") {
                        Ok((view, _)) => Some(Thumb {
                            tex: self.ui_renderer.register_texture(&view),
                            aspect,
                        }),
                        Err(e) => {
                            log::warn!("thumb upload {}: {e}", path.display());
                            None
                        }
                    }
                }
                Err(e) => {
                    log::warn!("thumb decode {}: {e}", path.display());
                    None
                }
            };
            loaded += 1;
            if start.elapsed().as_secs_f32() * 1000.0 >= budget_ms {
                break;
            }
        }
        if loaded > 0 {
            self.needs_redraw = true;
        }
        loaded
    }

    /// Begin (or reverse back into) the open animation.
    pub fn open(&mut self) {
        self.phase = Phase::Opening;
        self.tween = Tween::new(0.0, 1.0, 0.16);
        self.needs_redraw = true;
    }

    /// Fade out, then unmap.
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
                    self.unmap();
                } else {
                    self.needs_redraw = true;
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
        self.hover = None;
    }

    pub fn configure(&mut self, width: u32, height: u32) {
        let (w, h) = if width == 0 || height == 0 {
            if self.size.0 == 0 {
                (1920, 1080)
            } else {
                self.size
            }
        } else {
            (width, height)
        };
        self.size = (w, h);
        self.config.width = w.max(1);
        self.config.height = h.max(1);
        self.surface.configure(&self.ctx.device, &self.config);
        self.configured = true;
        self.needs_redraw = true;
    }

    fn geom(&self, pad: f32) -> Geom {
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        let pw = (w * 0.82).clamp(520.0, 1100.0);
        let ph = (h * 0.8).clamp(380.0, 780.0);
        let panel = Rect::new((w - pw) * 0.5, (h - ph) * 0.5, pw, ph);
        let inner = panel.shrink(Insets::uniform(pad));
        let gap = 10.0;
        let cols = (((inner.w + gap) / 190.0) as usize)
            .clamp(2, 7)
            .max(1)
            .min(self.items.len().max(1));
        let cell_w = (inner.w - gap * (cols as f32 - 1.0)) / cols as f32;
        let cell_h = cell_w * 0.66;
        let rows = if self.items.is_empty() {
            0
        } else {
            (self.items.len() + cols - 1) / cols
        };
        Geom {
            panel,
            inner,
            cell_w,
            cell_h,
            gap,
            cols,
            rows,
        }
    }

    pub fn interact(&mut self, ui: &mut Ui, theme: &Theme) -> Action {
        if self.phase != Phase::Open || !self.configured {
            return Action::None;
        }
        if ui.key_pressed(Key::Escape) {
            return Action::Close;
        }

        let g = self.geom(theme.padding);
        let content_h = g.content_h();
        self.list.interact(ui, g.inner, content_h);

        if ui.pressed() && !g.panel.contains(ui.pointer) {
            return Action::Close;
        }

        self.hover = None;
        let scroll = self.list.offset();
        for idx in 0..self.items.len() {
            let cell = g.cell(idx, scroll);
            if g.inner.contains(ui.pointer) && cell.contains(ui.pointer) {
                self.hover = Some(idx);
                break;
            }
        }

        if let Some(idx) = self.hover {
            let cell = g.cell(idx, scroll);
            let id = 5_000_000 + idx as u64;
            ui.capture(id, cell);
            if ui.click(id, cell) || ui.key_pressed(Key::Enter) {
                return Action::Apply(self.items[idx].path.clone());
            }
        }
        Action::None
    }

    pub fn paint(&self, list: &mut DrawList, theme: &Theme) {
        if self.phase == Phase::Hidden || !self.configured {
            return;
        }
        let op = self.opacity;
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        list.fill_rect(
            Rect::new(0.0, 0.0, w, h),
            Color::new(0.0, 0.0, 0.0, 0.55 * op),
            0.0,
        );

        let g = self.geom(theme.padding);
        let center = g.panel.center();
        let pw = g.panel.w * self.scale;
        let ph = g.panel.h * self.scale;
        let panel = Rect::new(center.x - pw * 0.5, center.y - ph * 0.5, pw, ph);
        let shadow = raven_gfx::Shadow {
            offset: [0.0, theme.shadow_lift],
            blur: theme.shadow_blur,
            color: fade(theme.shadow_color, op),
        };
        list.panel(
            panel,
            fade(theme.background, op),
            theme.radius,
            1.0,
            fade(theme.border, op),
            Some(shadow),
        );

        list.set_scissor(Some(g.inner.to_px()));
        let scroll = self.list.offset();
        let content_h = g.content_h();
        for idx in 0..self.items.len() {
            let cell = g.cell(idx, scroll);
            if cell.bottom() < g.inner.y || cell.y > g.inner.bottom() {
                continue;
            }
            let hovered = self.hover == Some(idx);
            let current = self.current == self.items[idx].path;
            let bg = if hovered {
                theme.surface_hover
            } else {
                theme.surface
            };
            list.fill_rect(cell, fade(bg, op), theme.radius_small);
            match &self.thumbs[idx] {
                Some(t) => {
                    let inner_cell = cell.shrink(Insets::uniform(4.0));
                    let (dw, dh) = fit(inner_cell.size(), t.aspect);
                    let dst = Rect::new(
                        cell.center().x - dw * 0.5,
                        cell.center().y - dh * 0.5,
                        dw,
                        dh,
                    );
                    list.quad(
                        t.tex,
                        dst,
                        [0.0, 0.0, 1.0, 1.0],
                        Color::WHITE.with_alpha(op),
                    );
                }
                None => {
                    let ph = cell.shrink(Insets::uniform(6.0));
                    list.fill_rect(ph, fade(theme.surface_active, op), theme.radius_small);
                }
            }
            if hovered || current {
                let (bw, bc) = if current {
                    (3.0, theme.accent)
                } else {
                    (2.0, theme.accent.with_alpha(0.7))
                };
                list.stroke_rect(cell, fade(bc, op), theme.radius_small, bw);
            }
        }
        list.set_scissor(None);
        self.list
            .paint_scrollbar(list, theme, g.inner, content_h);
    }

    /// Present one frame; returns false if the surface was lost (caller reconfigures).
    pub fn draw(&mut self, cmds: &[raven_gfx::DrawCmd]) -> Result<(), wgpu::SurfaceError> {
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
        self.needs_redraw = true;
    }
}

fn fade(c: Color, opacity: f32) -> Color {
    c.with_alpha(c.a * opacity)
}

fn fit(size: raven_core::geometry::Size, aspect: f32) -> (f32, f32) {
    if size.w / size.h > aspect {
        let h = size.h;
        (h * aspect, h)
    } else {
        let w = size.w;
        (w, w / aspect)
    }
}
