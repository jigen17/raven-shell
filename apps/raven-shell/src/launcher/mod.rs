//! App launcher: fullscreen overlay — a search field on top, a scrollable
//! grid of installed applications below (icon + label), fuzzy-filtered as
//! you type. Entry icons decode on the shell's workers (PNG straight
//! through, SVG rasterized); entries without a resolvable icon get a
//! deterministic letter tile instead.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use raven_core::anim::Tween;
use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_gfx::{upload_rgba, DrawList, GfxContext, TextureId, UiRenderer};
use raven_core::error::LaunchError;
use raven_decode::IconIndex;
use raven_services::desktopentry::{scan_applications, DesktopEntries, DesktopEntry};
use raven_ui::{text, FieldEvent, Key, Style, TextInput, Theme, Ui};
use smithay_client_toolkit::shell::wlr_layer::LayerSurface;
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::Connection;

const SEARCH_ID: u64 = 2;
const CELL_W: f32 = 104.0;
const CELL_H: f32 = 112.0;
const GAP: f32 = 6.0;
const ICON: f32 = 64.0;
const PAD: f32 = 24.0;
const FIELD_H: f32 = 46.0;
const LERP_SPEED: f32 = 14.0;
/// Fuzzy hits shown while searching; the grid scrolls past that.
const SEARCH_LIMIT: usize = 64;

pub enum Action {
    None,
    Close,
    Launch(usize),
}

/// Icon lifecycle per entry id, kept across rescans so reopening the
/// launcher never re-decodes what it already has.
enum IconSlot {
    Pending,
    Loading,
    Ready { tex: TextureId, aspect: f32 },
    Letter,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Hidden,
    Opening,
    Open,
    Closing,
    /// Waiting for a frame callback after the last present before unmapping
    /// (the picker's flush handshake — see its docs).
    Flushing,
}

struct Geom {
    panel: Rect,
    field: Rect,
    grid: Rect,
    cols: usize,
    rows: usize,
}

pub struct Launcher {
    pub layer: LayerSurface,
    pub layer_id: raven_wayland::layer::LayerId,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    ctx: Arc<GfxContext>,
    ui_renderer: UiRenderer,
    pub size: (u32, u32),
    pub configured: bool,
    phase: Phase,
    tween: Tween,
    opacity: f32,
    /// Icon results from a previous instance (recreated after a compositor
    /// close) are dropped.
    pub gen: u32,
    apps: DesktopEntries,
    icons: IconIndex,
    desktops: Vec<String>,
    slots: HashMap<String, IconSlot>,
    /// Filtered entry indices, selection, and animated scroll offset.
    vis: Vec<usize>,
    sel: usize,
    scroll: f32,
    scroll_target: f32,
    query: String,
    hover: Option<usize>,
    field: TextInput,
    font_px: f32,
    font: &'static str,
    pub frame_pending: bool,
    pub needs_redraw: bool,
    flush_wait: f32,
}

impl Launcher {
    /// Build the surface wrapper and GPU pipeline. Heavy work (icon index,
    /// .desktop scan) is deferred to `open()` so creation stays fast and
    /// never blocks the event loop long enough to trip the watchdog.
    pub fn create(
        conn: &Connection,
        layer: LayerSurface,
        layer_id: raven_wayland::layer::LayerId,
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
        let ui_renderer = UiRenderer::new(ctx.clone(), format);

        Ok(Self {
            layer,
            layer_id,
            surface,
            config,
            ctx,
            ui_renderer,
            size: (0, 0),
            configured: false,
            phase: Phase::Hidden,
            tween: Tween::new(0.0, 1.0, 0.16),
            opacity: 0.0,
            gen: 0,
            apps: DesktopEntries::new(Vec::new(), &[]),
            icons: IconIndex::default(),
            desktops: current_desktops(),
            slots: HashMap::new(),
            vis: Vec::new(),
            sel: 0,
            scroll: 0.0,
            scroll_target: 0.0,
            query: String::new(),
            hover: None,
            field: TextInput::new(SEARCH_ID).placeholder("Search applications"),
            font_px: Theme::material().font_size,
            font: Theme::material().font,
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

    /// Icon decodes in flight on workers right now.
    pub fn loading_count(&self) -> usize {
        self.slots
            .values()
            .filter(|s| matches!(s, IconSlot::Loading))
            .count()
    }

    /// Claim the next icon decode among the visible entries: marks the
    /// slot `Loading` and returns its entry index and path for
    /// [`crate::jobs::Job::Icon`].
    pub fn take_pending_icon(&mut self) -> Option<(usize, PathBuf)> {
        for &i in &self.vis {
            let Some(entry) = self.apps.all().get(i) else {
                continue;
            };
            if !matches!(self.slots.get(&entry.id), Some(IconSlot::Pending)) {
                continue;
            }
            let path = entry
                .icon
                .as_deref()
                .and_then(|name| self.icons.get(name));
            let Some(path) = path else {
                // the index lost the name since resolve: fall back to a tile
                self.slots.insert(entry.id.clone(), IconSlot::Letter);
                continue;
            };
            self.slots.insert(entry.id.clone(), IconSlot::Loading);
            return Some((i, path));
        }
        None
    }

    /// Apply a finished icon decode (main thread: GPU upload only).
    pub fn on_icon(
        &mut self,
        idx: usize,
        result: Result<raven_decode::DecodedImage, String>,
    ) {
        let Some(entry) = self.apps.all().get(idx) else {
            return;
        };
        let id = entry.id.clone();
        let slot = match result {
            Ok(img) => {
                let aspect = img.aspect();
                let ctx = Arc::clone(&self.ctx);
                match upload_rgba(&ctx, &img, "launcher icon") {
                    Ok((view, _)) => IconSlot::Ready {
                        tex: self.ui_renderer.register_texture(&view),
                        aspect,
                    },
                    Err(e) => {
                        log::warn!("icon upload {}: {e}", entry.name);
                        IconSlot::Letter
                    }
                }
            }
            Err(e) => {
                log::debug!("icon {}: {e}", entry.name);
                IconSlot::Letter
            }
        };
        self.slots.insert(id, slot);
        self.needs_redraw = true;
    }

    /// Rescan the .desktop files (so installs since the last open appear),
    /// reset the search, and begin the open animation. The icon index is
    /// built on first open only — it's expensive and doesn't change.
    pub fn open(&mut self, ui: &mut Ui) {
        log::info!("launcher open");
        if self.icons.is_empty() {
            let t = std::time::Instant::now();
            self.icons = IconIndex::build();
            log::info!("launcher icon index built in {:?}", t.elapsed());
        }
        let entries = scan_applications();
        self.apps = DesktopEntries::new(entries, &self.desktops);
        self.field.clear();
        ui.blur();
        self.query.clear();
        self.scroll = 0.0;
        self.scroll_target = 0.0;
        self.resolve_missing_slots();
        self.rebuild_vis();
        text::prewarm(
            &mut self.ui_renderer,
            "Search applications",
            self.font_px,
            self.font,
            text::Weight::Regular,
        );
        self.phase = Phase::Opening;
        self.tween = Tween::new(0.0, 1.0, 0.16);
        self.needs_redraw = true;
    }

    /// Seed a slot state for every entry that has none: `Letter` when there
    /// is no `Icon=` or the index doesn't know the name, `Pending` when a
    /// decode should be queued.
    fn resolve_missing_slots(&mut self) {
        for entry in self.apps.all() {
            if self.slots.contains_key(&entry.id) {
                continue;
            }
            let known = entry
                .icon
                .as_deref()
                .is_some_and(|name| self.icons.get(name).is_some());
            let slot = if known {
                IconSlot::Pending
            } else {
                IconSlot::Letter
            };
            self.slots.insert(entry.id.clone(), slot);
        }
    }

    /// Adopt the shell's theme: the font size drives the field and labels;
    /// redraw when on screen.
    pub fn apply_theme(&mut self, theme: &Theme) {
        if self.font_px != theme.font_size || self.font != theme.font {
            self.font_px = theme.font_size;
            self.font = theme.font;
            text::prewarm(
                &mut self.ui_renderer,
                "Search applications",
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
        log::info!("launcher request_close");
        if matches!(self.phase, Phase::Opening | Phase::Open) {
            self.phase = Phase::Closing;
            self.tween = Tween::new(0.0, 1.0, 0.13);
            self.needs_redraw = true;
        }
    }

    pub fn advance(&mut self, dt: f32) {
        if (self.scroll - self.scroll_target).abs() > 0.5 {
            let k = 1.0 - (-dt * LERP_SPEED).exp();
            self.scroll += (self.scroll_target - self.scroll) * k;
            self.needs_redraw = true;
        } else if self.scroll != self.scroll_target {
            self.scroll = self.scroll_target;
            self.needs_redraw = true;
        }
        match self.phase {
            Phase::Opening => {
                self.opacity = self.tween.advance(dt);
                if self.tween.done() {
                    self.phase = Phase::Open;
                    self.opacity = 1.0;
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
                    log::warn!("launcher frame flush timed out, unmapping anyway");
                    self.unmap();
                }
            }
            Phase::Open | Phase::Hidden => {}
        }
    }

    fn unmap(&mut self) {
        log::info!("launcher unmap");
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

    pub fn configure(&mut self, size: (u32, u32), force: bool) {
        let w = size.0.max(1);
        let h = size.1.max(1);
        let rebuild = force
            || !self.configured
            || self.config.width != w
            || self.config.height != h;
        self.size = (w, h);
        self.config.width = w;
        self.config.height = h;
        if rebuild {
            log::info!("launcher surface configure {w}x{h} (force={force})");
            if !raven_gfx::configure_surface(&self.surface, &self.ctx, &mut self.config) {
                log::warn!("launcher configure skipped (surface lost, no capabilities)");
                return;
            }
        }
        self.configured = true;
        self.needs_redraw = true;
    }

    fn geom(&self) -> Geom {
        let vw = self.size.0 as f32;
        let vh = self.size.1 as f32;
        let panel_w = 900.0f32.min((vw - 48.0).max(320.0));
        let panel_h = 640.0f32.min((vh - 48.0).max(240.0));
        let panel = Rect::new((vw - panel_w) * 0.5, (vh - panel_h) * 0.5, panel_w, panel_h);
        let field = Rect::new(panel.x + PAD, panel.y + PAD, panel.w - 2.0 * PAD, FIELD_H);
        let grid_y = field.y + field.h + PAD * 0.75;
        let grid = Rect::new(
            panel.x + PAD,
            grid_y,
            panel.w - 2.0 * PAD,
            (panel.y + panel.h - PAD - grid_y).max(CELL_H),
        );
        let cols = (((grid.w + GAP) / (CELL_W + GAP)) as usize).max(1);
        let rows = (((grid.h + GAP) / (CELL_H + GAP)) as usize).max(1);
        Geom {
            panel,
            field,
            grid,
            cols,
            rows,
        }
    }

    fn cell_rect(&self, g: &Geom, i: usize) -> Rect {
        let col = i % g.cols;
        let row = i / g.cols;
        Rect::new(
            g.grid.x + col as f32 * (CELL_W + GAP),
            g.grid.y + row as f32 * (CELL_H + GAP) - self.scroll,
            CELL_W,
            CELL_H,
        )
    }

    /// Rebuild the filtered index list and reset the scroll; the previously
    /// selected entry survives the filter when it still matches.
    fn rebuild_vis(&mut self) {
        let q = self.query.trim().to_lowercase();
        let vis: Vec<usize> = if q.is_empty() {
            let mut idxs: Vec<usize> = (0..self.apps.all().len()).collect();
            idxs.sort_by(|a, b| {
                let na = self.apps.all()[*a].name.to_lowercase();
                let nb = self.apps.all()[*b].name.to_lowercase();
                na.cmp(&nb).then_with(|| a.cmp(b))
            });
            idxs
        } else {
            self.apps
                .fuzzy_search(&q, SEARCH_LIMIT)
                .into_iter()
                .map(|hit| {
                    self.apps
                        .all()
                        .iter()
                        .position(|e| std::ptr::eq(e, hit))
                        .expect("fuzzy hit comes from all()")
                })
                .collect()
        };
        self.vis = vis;
        self.sel = 0;
        self.scroll = 0.0;
        self.scroll_target = 0.0;
        self.hover = None;
    }

    /// Keep the selected cell inside the visible window after a move.
    fn reveal_sel(&mut self, g: &Geom) {
        if self.vis.is_empty() || g.cols == 0 {
            return;
        }
        let row_h = CELL_H + GAP;
        let row = self.sel / g.cols;
        let first = (self.scroll_target / row_h).floor() as usize;
        let last = first + g.rows - 1;
        if row < first {
            self.scroll_target = (row as f32 * row_h).max(0.0);
        } else if row > last {
            self.scroll_target = (row + 1 - g.rows) as f32 * row_h;
        }
        self.clamp_scroll(g);
    }

    fn clamp_scroll(&mut self, g: &Geom) {
        let row_h = CELL_H + GAP;
        let total_rows = self.vis.len().div_ceil(g.cols.max(1));
        let content_h = total_rows as f32 * row_h - GAP;
        let max = (content_h - g.grid.h).max(0.0);
        self.scroll_target = self.scroll_target.clamp(0.0, max);
    }

    pub fn interact(&mut self, ui: &mut Ui) -> Action {
        if self.phase != Phase::Open || !self.configured {
            return Action::None;
        }

        let g = self.geom();
        let focus_before = self.field.focused();
        let hover_before = self.hover;
        if !ui.is_focused(SEARCH_ID) && ui.keys().iter().any(|k| matches!(k, Key::Char(_))) {
            ui.focus(SEARCH_ID);
        }
        let field_ev = self.field.interact(ui, g.field);
        if self.field.focused() != focus_before {
            self.needs_redraw = true;
        }
        if ui.key_pressed(Key::Escape) && field_ev != FieldEvent::Blurred {
            return Action::Close;
        }

        if self.field.text() != self.query {
            self.query = self.field.text().to_owned();
            self.rebuild_vis();
            self.needs_redraw = true;
        }

        if !self.vis.is_empty() {
            let focused = ui.is_focused(SEARCH_ID);
            let n = self.vis.len() as i64;
            let cols = g.cols as i64;
            let wrap = |v: i64| ((v % n + n) % n) as usize;
            let before = self.sel;
            if ui.key_pressed(Key::Home) && !focused {
                self.sel = 0;
            } else if ui.key_pressed(Key::End) && !focused {
                self.sel = (n - 1) as usize;
            } else if ui.key_pressed(Key::ArrowDown) {
                self.sel = wrap(self.sel as i64 + cols);
            } else if ui.key_pressed(Key::ArrowUp) {
                self.sel = wrap(self.sel as i64 - cols);
            } else if ui.key_pressed(Key::PageDown) {
                self.sel = wrap(self.sel as i64 + cols * g.rows as i64);
            } else if ui.key_pressed(Key::PageUp) {
                self.sel = wrap(self.sel as i64 - cols * g.rows as i64);
            } else if !focused && ui.key_pressed(Key::ArrowRight) {
                self.sel = wrap(self.sel as i64 + 1);
            } else if !focused && ui.key_pressed(Key::ArrowLeft) {
                self.sel = wrap(self.sel as i64 - 1);
            }
            if self.sel != before {
                self.reveal_sel(&g);
                self.needs_redraw = true;
            }
        }

        if ui.scroll.abs() > 0.01 && !self.vis.is_empty() {
            self.scroll_target += ui.scroll * 48.0;
            self.clamp_scroll(&g);
            self.needs_redraw = true;
        }

        self.hover = None;
        if !self.vis.is_empty() {
            for i in 0..self.vis.len() {
                let cell = self.cell_rect(&g, i);
                if cell.y + cell.h < g.grid.y || cell.y > g.grid.y + g.grid.h {
                    continue;
                }
                if cell.contains(ui.pointer) {
                    self.hover = Some(i);
                    break;
                }
            }
        }
        if self.hover != hover_before {
            self.needs_redraw = true;
        }

        if ui.pressed() && !g.panel.contains(ui.pointer) && self.hover.is_none() {
            return Action::Close;
        }

        if let Some(i) = self.hover {
            let cell = self.cell_rect(&g, i);
            let id = 6_000_000 + i as u64;
            ui.capture(id, cell);
            if ui.click(id, cell) {
                if let Some(&entry) = self.vis.get(i) {
                    return Action::Launch(entry);
                }
            }
        }

        if ui.key_pressed(Key::Enter) || field_ev == FieldEvent::Submitted {
            if let Some(&entry) = self.vis.get(self.sel) {
                return Action::Launch(entry);
            }
        }
        Action::None
    }

    /// Spawn the selected entry's command (detached; errors are the caller's
    /// to log).
    pub fn launch(&self, idx: usize) -> Result<(), LaunchError> {
        self.apps
            .all()
            .get(idx)
            .ok_or_else(|| LaunchError::ActionNotFound {
                entry_id: format!("index {idx}"),
                action_id: String::new(),
            })?
            .execute()
    }

    pub fn paint(&self, list: &mut DrawList, theme: &Theme) {
        if self.phase == Phase::Hidden || !self.configured {
            return;
        }
        let op = self.opacity;
        let (vw, vh) = (self.size.0 as f32, self.size.1 as f32);
        let g = self.geom();

        // Backdrop dim — Nothing uses a deeper black, Rams a lighter one.
        let scrim_alpha = match theme.style {
            Style::Nothing => 0.55,
            Style::Rams => 0.30,
            _ => 0.45,
        };
        list.fill_rect(
            Rect::new(0.0, 0.0, vw, vh),
            Color::new(0.0, 0.0, 0.0, scrim_alpha * op),
            0.0,
        );

        self.paint_panel(list, theme, &g, op);
        self.paint_decoration(list, theme, &g, op);

        if op > 0.95 {
            self.field.paint(list, theme, g.field);
        }

        list.set_scissor(Some(g.grid.to_px()));
        for i in 0..self.vis.len() {
            let cell = self.cell_rect(&g, i);
            if cell.y + cell.h < g.grid.y || cell.y > g.grid.y + g.grid.h {
                continue;
            }
            let entry = &self.apps.all()[self.vis[i]];
            let hovered = self.hover == Some(i);
            let selected = self.sel == i;
            self.paint_cell(list, theme, &cell, entry, hovered, selected, op);
        }
        list.set_scissor(None);
    }

    /// Panel chrome: background, border, shadow — per style.
    fn paint_panel(&self, list: &mut DrawList, theme: &Theme, g: &Geom, op: f32) {
        let shadow = theme.shadow_opt().map(|mut s| {
            s.color = fade(s.color, op);
            s
        });
        match theme.style {
            Style::Nothing => {
                // Dark card, flat, thin grey border — no shadow.
                list.panel(
                    g.panel,
                    fade(Color::from_hex(0x0e0e0e), op),
                    32.0,
                    1.0,
                    fade(Color::from_hex(0x2a2a2a), op),
                    None,
                );
            }
            Style::Rams => {
                // Paper card, minimal radius, hairline border.
                list.panel(
                    g.panel,
                    fade(theme.background, op),
                    4.0,
                    1.0,
                    fade(theme.border, op),
                    shadow,
                );
            }
            Style::MacOs => {
                // Translucent glass — uses the theme's alpha background.
                list.panel(
                    g.panel,
                    fade(theme.background, op),
                    34.0,
                    1.0,
                    fade(theme.border, op),
                    shadow,
                );
            }
            _ => {
                // Material / OneUI / default — soft rounded panel.
                list.panel(
                    g.panel,
                    fade(theme.background.with_alpha(0.96), op),
                    theme.radius,
                    1.0,
                    fade(theme.border, op),
                    shadow,
                );
            }
        }
    }

    /// Style-specific background decoration behind the panel.
    fn paint_decoration(&self, list: &mut DrawList, theme: &Theme, g: &Geom, op: f32) {
        match theme.style {
            Style::Material => {
                // Soft organic blobs behind the panel — M3 Expressive signature.
                let cx = g.panel.x + g.panel.w * 0.5;
                let cy = g.panel.y + g.panel.h * 0.5;
                let blob1 = Rect::new(cx - 180.0, cy - 140.0, 200.0, 200.0);
                let blob2 = Rect::new(cx + 40.0, cy + 20.0, 160.0, 160.0);
                list.fill_rect(
                    blob1,
                    fade(Color::from_hex(0xd0bcff).with_alpha(0.12), op),
                    100.0,
                );
                list.fill_rect(
                    blob2,
                    fade(Color::from_hex(0xffd8e4).with_alpha(0.10), op),
                    80.0,
                );
            }
            _ => {}
        }
    }

    /// One grid cell: background, icon tile, label — per style.
    fn paint_cell(
        &self,
        list: &mut DrawList,
        theme: &Theme,
        cell: &Rect,
        entry: &DesktopEntry,
        hovered: bool,
        selected: bool,
        op: f32,
    ) {
        // Cell background + selection border.
        match theme.style {
            Style::Nothing => {
                // Transparent cells; selected gets a white outline.
                if selected {
                    list.stroke_rect(*cell, fade(Color::WHITE, op), 18.0, 1.5);
                } else if hovered {
                    list.fill_rect(
                        *cell,
                        fade(Color::new(1.0, 1.0, 1.0, 0.06), op),
                        18.0,
                    );
                }
            }
            Style::Rams => {
                // Paper tiles: subtle fill, hairline border when selected.
                let bg = if selected {
                    theme.surface_active
                } else if hovered {
                    theme.surface_hover
                } else {
                    theme.surface
                };
                list.fill_rect(*cell, fade(bg, op), 3.0);
                if selected {
                    list.stroke_rect(*cell, fade(theme.accent, op), 3.0, 1.5);
                }
            }
            Style::MacOs => {
                // Translucent hover/selection on glass.
                let bg = if selected {
                    theme.accent.with_alpha(0.20)
                } else if hovered {
                    theme.surface_hover
                } else {
                    Color::TRANSPARENT
                };
                if bg.a > 0.0 {
                    list.fill_rect(*cell, fade(bg, op), 16.0);
                }
                if selected {
                    list.stroke_rect(*cell, fade(theme.accent, op), 16.0, 1.5);
                }
            }
            _ => {
                // Material / OneUI — soft filled cells.
                let bg = if selected {
                    theme.accent.with_alpha(0.16)
                } else if hovered {
                    theme.surface_hover
                } else {
                    Color::TRANSPARENT
                };
                if bg.a > 0.0 {
                    list.fill_rect(*cell, fade(bg, op), theme.radius_small);
                }
                if selected {
                    list.stroke_rect(*cell, fade(theme.accent, op), theme.radius_small, 1.5);
                }
            }
        }

        // Icon tile.
        self.paint_icon_tile(list, theme, cell, entry, op);

        // Label.
        self.paint_label(list, theme, cell, entry, selected, op);
    }

    /// Icon tile shape and letter-tile color — per style.
    fn paint_icon_tile(
        &self,
        list: &mut DrawList,
        theme: &Theme,
        cell: &Rect,
        entry: &DesktopEntry,
        op: f32,
    ) {
        let tile = Rect::new(
            cell.x + (CELL_W - ICON) * 0.5,
            cell.y + 12.0,
            ICON,
            ICON,
        );

        match self.slots.get(&entry.id) {
            Some(IconSlot::Ready { tex, aspect }) => {
                // Real icon — draw with style-specific tile treatment behind it.
                match theme.style {
                    Style::Nothing => {
                        // Outlined circle behind the icon.
                        list.fill_rect(
                            Rect::new(tile.x + 2.0, tile.y + 2.0, ICON - 4.0, ICON - 4.0),
                            fade(Color::from_hex(0x0e0e0e), op),
                            (ICON - 4.0) * 0.5,
                        );
                        list.stroke_rect(
                            Rect::new(tile.x + 2.0, tile.y + 2.0, ICON - 4.0, ICON - 4.0),
                            fade(Color::WHITE, op),
                            (ICON - 4.0) * 0.5,
                            1.5,
                        );
                    }
                    Style::Rams => {
                        // Paper tile with hairline.
                        list.fill_rect(
                            Rect::new(tile.x + 4.0, tile.y + 4.0, ICON - 8.0, ICON - 8.0),
                            fade(Color::from_hex(0xf7f5f0), op),
                            3.0,
                        );
                        list.stroke_rect(
                            Rect::new(tile.x + 4.0, tile.y + 4.0, ICON - 8.0, ICON - 8.0),
                            fade(theme.border, op),
                            3.0,
                            1.0,
                        );
                    }
                    _ => {}
                }
                let dst = contain(*aspect, tile);
                list.quad(*tex, dst, [0.0, 0.0, 1.0, 1.0], Color::WHITE.with_alpha(op));
                // Nothing's red signal dot.
                if theme.style == Style::Nothing {
                    list.fill_rect(
                        Rect::new(tile.x + ICON - 14.0, tile.y + 2.0, 12.0, 12.0),
                        fade(Color::from_hex(0xd71921), op),
                        6.0,
                    );
                }
            }
            _ => {
                // Letter tile — per-style treatment.
                let letter: String = entry
                    .name
                    .chars()
                    .next()
                    .map(|c| c.to_uppercase().collect())
                    .unwrap_or_default();
                let px = 26.0;
                match theme.style {
                    Style::Material => {
                        // Organic blob background (M3 Expressive squircle).
                        let blob = Rect::new(tile.x + 4.0, tile.y + 4.0, ICON - 8.0, ICON - 8.0);
                        list.fill_rect(
                            blob,
                            fade(Color::from_hex(0xd0bcff), op),
                            (ICON - 8.0) * 0.45,
                        );
                        let lw = text::width(&letter, px, self.font, text::Weight::Semibold);
                        text::draw(
                            list,
                            &letter,
                            tile.x + (ICON - lw) * 0.5,
                            tile.y + (ICON - px) * 0.5 + px * 0.08,
                            px,
                            fade(Color::from_hex(0x381e72), op),
                            self.font,
                            text::Weight::Semibold,
                        );
                    }
                    Style::Nothing => {
                        // Outlined circle, white letter, red dot.
                        let circle = Rect::new(tile.x + 2.0, tile.y + 2.0, ICON - 4.0, ICON - 4.0);
                        list.fill_rect(
                            Rect::new(tile.x + 4.0, tile.y + 4.0, ICON - 8.0, ICON - 8.0),
                            fade(Color::from_hex(0x0e0e0e), op),
                            (ICON - 8.0) * 0.5,
                        );
                        list.stroke_rect(circle, fade(Color::WHITE, op), (ICON - 4.0) * 0.5, 1.5);
                        list.fill_rect(
                            Rect::new(tile.x + ICON - 14.0, tile.y + 2.0, 12.0, 12.0),
                            fade(Color::from_hex(0xd71921), op),
                            6.0,
                        );
                        let lw = text::width(&letter, px, self.font, text::Weight::Semibold);
                        text::draw(
                            list,
                            &letter,
                            tile.x + (ICON - lw) * 0.5,
                            tile.y + (ICON - px) * 0.5 + px * 0.08,
                            px,
                            fade(Color::WHITE, op),
                            self.font,
                            text::Weight::Semibold,
                        );
                    }
                    Style::MacOs => {
                        // Rounded gray tile (SF Symbols style).
                        let tile_bg = Rect::new(tile.x + 4.0, tile.y + 4.0, ICON - 8.0, ICON - 8.0);
                        list.fill_rect(
                            tile_bg,
                            fade(Color::from_hex(0x6e6e73), op),
                            (ICON - 8.0) * 0.22,
                        );
                        let lw = text::width(&letter, px, self.font, text::Weight::Semibold);
                        text::draw(
                            list,
                            &letter,
                            tile.x + (ICON - lw) * 0.5,
                            tile.y + (ICON - px) * 0.5 + px * 0.08,
                            px,
                            fade(Color::WHITE, op),
                            self.font,
                            text::Weight::Semibold,
                        );
                    }
                    Style::Rams => {
                        // Paper tile with Braun orange dot.
                        let tile_bg = Rect::new(tile.x + 4.0, tile.y + 4.0, ICON - 8.0, ICON - 8.0);
                        list.fill_rect(
                            tile_bg,
                            fade(Color::from_hex(0xf7f5f0), op),
                            3.0,
                        );
                        list.stroke_rect(
                            tile_bg,
                            fade(theme.border, op),
                            3.0,
                            1.0,
                        );
                        list.fill_rect(
                            Rect::new(tile.x + ICON - 16.0, tile.y + 4.0, 8.0, 8.0),
                            fade(theme.accent, op),
                            4.0,
                        );
                        let lw = text::width(&letter, px, self.font, text::Weight::Semibold);
                        text::draw(
                            list,
                            &letter,
                            tile.x + (ICON - lw) * 0.5,
                            tile.y + (ICON - px) * 0.5 + px * 0.08,
                            px,
                            fade(theme.text, op),
                            self.font,
                            text::Weight::Semibold,
                        );
                    }
                    _ => {
                        // Default: deterministic color tile.
                        let c = tile_color(&entry.id);
                        list.fill_rect(tile, fade(c, op), theme.radius_small);
                        let lw = text::width(&letter, px, self.font, text::Weight::Semibold);
                        text::draw(
                            list,
                            &letter,
                            tile.x + (ICON - lw) * 0.5,
                            tile.y + (ICON - px) * 0.5 + px * 0.08,
                            px,
                            fade(Color::WHITE, op),
                            self.font,
                            text::Weight::Semibold,
                        );
                    }
                }
            }
        }
    }

    /// Label under the icon — per style.
    fn paint_label(
        &self,
        list: &mut DrawList,
        theme: &Theme,
        cell: &Rect,
        entry: &DesktopEntry,
        selected: bool,
        op: f32,
    ) {
        let label_px = theme.font_size_small;
        let weight = match theme.style {
            Style::Nothing => text::Weight::Bold,
            Style::Rams => text::Weight::Bold,
            _ => text::Weight::Regular,
        };
        let name = if theme.style == Style::Nothing {
            // Nothing uppercases everything.
            theme.caps(&entry.name).into_owned()
        } else {
            entry.name.clone()
        };
        let label = text::ellipsize(&name, label_px, CELL_W - 8.0, self.font, weight);
        let lw = text::width(&label, label_px, self.font, weight);
        let color = match theme.style {
            Style::Nothing => {
                if selected {
                    theme.text
                } else {
                    theme.text_dim
                }
            }
            _ => {
                if selected {
                    theme.text
                } else {
                    theme.text_dim
                }
            }
        };
        text::draw(
            list,
            &label,
            cell.x + (CELL_W - lw) * 0.5,
            cell.y + 12.0 + ICON + 8.0,
            label_px,
            fade(color, op),
            self.font,
            weight,
        );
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
                label: Some("launcher encoder"),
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

/// `$XDG_CURRENT_DESKTOP` split on `:` — the OnlyShowIn/NotShowIn filter.
fn current_desktops() -> Vec<String> {
    std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn fade(c: Color, opacity: f32) -> Color {
    c.with_alpha(c.a * opacity)
}

/// Down-scale `aspect` into `r` preserving proportions (letterbox box).
fn contain(aspect: f32, r: Rect) -> Rect {
    let ra = r.w / r.h.max(1.0);
    if aspect > ra {
        let h = r.w / aspect.max(0.001);
        Rect::new(r.x, r.y + (r.h - h) * 0.5, r.w, h)
    } else {
        let w = r.h * aspect;
        Rect::new(r.x + (r.w - w) * 0.5, r.y, w, r.h)
    }
}

/// Deterministic per-id tile color for iconless entries.
fn tile_color(id: &str) -> Color {
    const PALETTE: [Color; 8] = [
        Color::rgb(0.36, 0.45, 0.72),
        Color::rgb(0.31, 0.58, 0.56),
        Color::rgb(0.55, 0.42, 0.70),
        Color::rgb(0.70, 0.45, 0.36),
        Color::rgb(0.38, 0.60, 0.42),
        Color::rgb(0.68, 0.38, 0.52),
        Color::rgb(0.42, 0.55, 0.66),
        Color::rgb(0.62, 0.56, 0.34),
    ];
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    id.hash(&mut h);
    PALETTE[(h.finish() % PALETTE.len() as u64) as usize]
}
