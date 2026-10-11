//! The polkit password dialog: the popup Raven draws for a held
//! `BeginAuthentication` request. The agent itself only ever talks to the
//! bus — this panel is its face: what's being asked, who's asking, a
//! password field, and submit/cancel. A wrong password comes back as an
//! error line while the request stays held; the dialog closes on success,
//! on an external dismissal, or on Esc (which cancels the request).
//!
//! The card itself is per-preset: Material Expressive, Nothing OS,
//! macOS Tahoe and Dieter Rams each have their own shell, composition
//! and button row (matching the four mockups), while the original dark
//! and One UI looks keep the neutral layout.

use std::sync::Arc;

use raven_core::anim::Tween;
use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_gfx::{DrawList, GfxContext, UiRenderer};
use raven_services::dbus::polkit::{AuthIdentity, AuthRequest, PASSWORD_REJECTED};
use raven_ui::layout::{Align, Column, Justify, Rectangle, Row, Size, Spacer, Text, Widget};
use raven_ui::{
    text, FieldEvent, Fit, IconSource, Image, ImageStore, Key, PendingImage, Style, TextInput,
    Theme, Ui, Weight,
};
use smithay_client_toolkit::shell::wlr_layer::LayerSurface;
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::Connection;

/// Content padding of the neutral (default / One UI) card.
const PAD: f32 = 28.0;

/// Password field height of the neutral card.
const FIELD_H: f32 = 46.0;

/// Focus slot for the password field (one global `Ui`, one slot).
const FIELD_ID: u64 = 0xa017_0001;
/// The selected-user row (identity cycling when polkit offered several).
const SWITCH_ID: u64 = 0xa017_0002;

/// Bottom-right key hints, one line — the neutral card only.
const HINTS: &str = "enter authenticate    esc cancel";

/// Index of the password field inside the neutral/nothing top group —
/// [`AuthPanel::interact`] finds the field's hit area by walking the
/// same tree the paint uses. Material nests title+body, so its field is
/// child 3 (see `field_rect`).
const FIELD_INDEX: usize = 4;

/// The popup size the compositor is asked for, per preset. The neutral
/// card kept the original `640×300`; the mockup styles are tall cards.
pub fn card_size(theme: &Theme) -> (u32, u32) {
    match theme.style {
        Style::Material => (440, 584),
        Style::Nothing => (440, 576),
        Style::MacOs => (380, 384),
        Style::Rams => (440, 468),
        _ => (640, 300),
    }
}

/// What happened during `interact` this frame.
pub enum Action {
    None,
    /// Esc: cancel the held request and close.
    Cancel,
    /// Enter with a non-empty field: send the password to the helper.
    Submit(String),
    /// Tab or a click on the user row: the next offered identity is
    /// selected — the shell restarts the conversation under it.
    SwitchIdentity,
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
    scale: f32,
    font_px: f32,
    font_small: f32,
    pub frame_pending: bool,
    pub needs_redraw: bool,
    flush_wait: f32,
    /// The held request this dialog answers.
    pub req: AuthRequest,
    field: TextInput,
    /// The shell's current theme — the card tree reads colors from it
    /// when [`AuthPanel::paint`] adopts the latest.
    theme: Theme,
    /// Waiting for [`raven_services::dbus::polkit::PolkitHandle::respond`]
    /// to report back — input is frozen so the password can't be resubmitted.
    busy: bool,
    error: Option<String>,
    /// Which of polkitd's offered identities is selected (Quickshell's
    /// `selectedIdentity`) — an index into `req.identities`.
    selected: usize,
    /// A live `PAM_ERROR_MSG` / `PAM_TEXT_INFO` line for the status slot
    /// (Quickshell's `supplementaryMessage`).
    supplement: Option<(String, bool)>,
    /// Last size we asked the compositor for — `layer.set_size` fires
    /// only when the content's shape changes (status slot appearing).
    wanted: (u32, u32),
    /// The dialog's icon from the theme, decoded off-thread. Resolved
    /// before the tree is built (the layout `Widget` trait has no store),
    /// so `Icon` just draws what's here — procedural art stays as the
    /// backdrop and the themed image lands on top when it arrives.
    images: ImageStore,
    icon: Option<(raven_gfx::TextureId, f32)>,
}

impl AuthPanel {
    /// Build the surface wrapper and GPU pipeline for `layer`. The wgpu
    /// surface starts at 1×1 until the first configure arrives.
    pub fn create(
        conn: &Connection,
        layer: LayerSurface,
        layer_id: raven_wayland::layer::LayerId,
        req: AuthRequest,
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
        let theme = Theme::material();
        let wanted = card_size(&theme);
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
            scale: 0.96,
            font_px: theme.font_size,
            font_small: theme.font_size_small,
            frame_pending: false,
            needs_redraw: false,
            flush_wait: 0.0,
            req,
            field: TextInput::new(FIELD_ID).placeholder("Password").secret(),
            theme,
            busy: false,
            error: None,
            selected: 0,
            supplement: None,
            wanted,
            images: ImageStore::icons(),
            icon: None,
        })
    }

    /// The icon-theme name polkitd asked us to show, if any.
    fn icon_source(&self) -> Option<IconSource> {
        let name = self.req.icon_name.trim();
        (!name.is_empty()).then(|| IconSource::Name(name.to_string()))
    }

    /// How many icon decodes are in flight on workers right now.
    pub fn loading_count(&self) -> usize {
        self.images.loading_count()
    }

    /// Did this panel hand out `source` to a worker?
    pub fn owns(&self, source: &IconSource) -> bool {
        self.images.owns(source)
    }

    /// The next icon decode to hand to a worker.
    pub fn take_pending(&mut self) -> Option<PendingImage> {
        self.images.take_pending()
    }

    /// Apply a finished icon decode (main thread: GPU upload only).
    pub fn apply(
        &mut self,
        source: IconSource,
        result: Result<raven_decode::DecodedImage, String>,
    ) {
        self.images
            .apply(&self.ctx, &mut self.ui_renderer, source, result);
        self.needs_redraw = true;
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
        self.field.set_secret(true);
        self.error = None;
        self.supplement = None;
        self.selected = 0;
        self.busy = false;
    }

    /// The identity the submit path authenticates as (Quickshell's
    /// `selectedIdentity`; polkitd always offered at least one).
    pub fn selected_identity(&self) -> Option<&AuthIdentity> {
        self.req.identities.get(self.selected)
    }

    /// PAM's prompt says the response is echoed back — show what the
    /// user types (Quickshell's `responseVisible`).
    pub fn set_response_visible(&mut self, visible: bool) {
        self.field.set_secret(!visible);
        if self.is_visible() {
            self.needs_redraw = true;
        }
    }

    /// A `PAM_ERROR_MSG` / `PAM_TEXT_INFO` line for the status slot
    /// (Quickshell's `supplementaryMessage` + `supplementaryIsError`).
    pub fn set_supplement(&mut self, text: String, is_error: bool) {
        self.supplement = Some((text, is_error));
        if self.is_visible() {
            self.needs_redraw = true;
        }
    }

    /// Next offered identity — clears the field, because the password
    /// was meant for the previous user; `Action::SwitchIdentity` tells
    /// the shell to restart the helper conversation under the new one.
    fn cycle_identity(&mut self) {
        if self.req.identities.len() < 2 {
            return;
        }
        self.selected = (self.selected + 1) % self.req.identities.len();
        self.field.clear();
        self.error = None;
        self.supplement = None;
        self.needs_redraw = true;
    }

    /// Begin (or replay) the open animation and claim the keyboard focus.
    pub fn open(&mut self, ui: &mut Ui) {
        self.phase = Phase::Opening;
        self.tween = Tween::new(0.0, 1.0, 0.16);
        self.prewarm();
        self.sync_size();
        self.needs_redraw = true;
        ui.focus(FIELD_ID);
    }

    /// Adopt the shell's theme; redraw when on screen.
    pub fn apply_theme(&mut self, theme: &Theme) {
        self.theme = theme.clone();
        self.font_px = theme.font_size;
        self.font_small = theme.font_size_small;
        // Rams labels the field from the tree instead ("PASSWORD" sits
        // above it), every other style floats the hint inside the box.
        self.field
            .set_placeholder(if theme.style == Style::Rams { "" } else { "Password" });
        // The reused surface was created for whatever card size was up
        // the first time — restate the size so a style switch resizes it.
        let (w, h) = self.desired_size();
        self.wanted = (w, h);
        self.layer.set_size(w, h);
        self.layer.commit();
        self.prewarm();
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
        if matches!(self.phase, Phase::Opening | Phase::Open) {
            self.sync_size();
        }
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
    /// our own per-style card size is the sensible guess.
    pub fn configure(&mut self, size: (u32, u32), force: bool) {
        let (w, h) = (size.0.max(1), size.1.max(1));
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
        let focus_before = self.field.focused();
        let ev = self.field.interact(ui, rect);
        // Text, caret and focus-ring are the only things input can move
        // here — mark on exactly those, not on every event that passed.
        if ev != FieldEvent::None || self.field.focused() != focus_before {
            self.needs_redraw = true;
        }
        // Keyboard-only popup: the field holds focus for as long as the
        // dialog is up (a click-away must not strand the password box).
        if !self.field.focused() {
            ui.focus(FIELD_ID);
        }
        // Second identity offered: Tab, or a click on the user row,
        // cycles the selection — the shell restarts the conversation
        // under the newly selected username.
        if self.req.identities.len() > 1 {
            if ui.key_pressed(Key::Tab) {
                self.cycle_identity();
                return Action::SwitchIdentity;
            }
            let target = self.identity_rect();
            ui.capture(SWITCH_ID, target);
            if ui.click(SWITCH_ID, target) {
                self.cycle_identity();
                return Action::SwitchIdentity;
            }
        }
        if ev == FieldEvent::Submitted && !self.field.text().is_empty() {
            return Action::Submit(self.field.text().to_owned());
        }
        Action::None
    }

    /// The card's on-screen rect (the surface shrunk by the open tween).
    fn card_rect(&self) -> Rect {
        let (vw, vh) = (self.size.0 as f32, self.size.1 as f32);
        Rect::new(
            vw * 0.5 - vw * self.scale * 0.5,
            vh * 0.5 - vh * self.scale * 0.5,
            vw * self.scale,
            vh * self.scale,
        )
    }

    /// Material fits its content instead of the fixed table size: the
    /// mockup's rhythm (icon, 20-gap, title, 10-gap, body, chip, field,
    /// 20-gap, buttons) plus the status slot only when it will say
    /// something — that's how the card lands on the mockup's ~471px.
    fn material_height(&self) -> u32 {
        let theme = &self.theme;
        let lines = |s: &str, px: f32, w: f32, weight: text::Weight| {
            text::wrap(s, px, w, theme.font, weight).len().max(1) as f32
        };
        let title_h = 32.0 * 1.25 * lines("Authentication required", 32.0, 376.0, Weight::Heavy);
        let body_h = 16.0 * 1.25 * lines(&self.req.message, 16.0, 376.0, Weight::Regular);
        let status_h = if self.status_string(theme).is_empty() {
            0.0
        } else {
            8.0 + self.font_small * 1.25
        };
        let content = 88.0 + 20.0 + title_h + 10.0 + body_h + 20.0 + 30.0 + 20.0 + 64.0
            + 20.0
            + 56.0
            + status_h;
        (content + 64.0).round() as u32
    }

    /// The size to ask the compositor for: Material measures its tree,
    /// every other preset keeps the fixed table.
    fn desired_size(&self) -> (u32, u32) {
        if matches!(self.theme.style, Style::Material) {
            let (w, _) = card_size(&self.theme);
            (w, self.material_height())
        } else {
            card_size(&self.theme)
        }
    }

    /// Restate the surface size when the content changed shape (busy or
    /// error row appeared, style switched) — one send per change.
    fn sync_size(&mut self) {
        let want = self.desired_size();
        if want != self.wanted {
            self.wanted = want;
            self.layer.set_size(want.0, want.1);
            self.layer.commit();
        }
    }

    /// Where the selected user is drawn — the clickable identity target
    /// (only consulted when polkit offered more than one). Same walk as
    /// [`Self::field_rect`], per style: the macOS User Name row, the Rams
    /// spec-table User row, the legacy "Authenticate as" line, and the
    /// status slot for Material/Nothing, which show it nowhere else.
    fn identity_rect(&self) -> Rect {
        let root = self.card_tree();
        let content = root.place(self.card_rect());
        let outer = root.child_widget().expect("outer column");
        let groups = outer.place(content[0]);
        match self.theme.style {
            Style::MacOs => {
                let top = outer.child_at(0).expect("top group");
                let tops = top.place(groups[0]);
                let group = top.child_at(2).expect("field group");
                let inner = group.child_at(0).expect("group column");
                let rects = inner.place(group.place(tops[2])[0]);
                rects[0]
            }
            Style::Rams => {
                let body = outer.child_at(1).expect("body");
                let inner = body.child_at(0).expect("body column");
                let rects = inner.place(body.place(groups[1])[0]);
                let content_col = inner.child_at(0).expect("content column");
                let col = content_col.place(rects[0]);
                let table = content_col.child_at(1).expect("spec table");
                table.place(col[1])[1]
            }
            Style::Material | Style::Nothing => {
                let bottom = outer.child_at(1).expect("bottom group");
                bottom.place(groups[1])[1]
            }
            _ => {
                let top = outer.child_at(0).expect("top group");
                top.place(groups[0])[1]
            }
        }
    }

    /// The card shell — fill, corners, border, padding — shared by the
    /// full tree and the fading ghost during the open/close tween. The
    /// elevation shadow is added by [`AuthPanel::card_tree`] only (the
    /// ghost must not pop a shadow at 30% opacity).
    fn shell(&self, theme: &Theme, opacity: f32) -> Rectangle<'_> {
        let fade_c = |c: Color| fade(c, opacity);
        match theme.style {
            Style::Material => Rectangle::new()
                .width(Size::Parent)
                .height(Size::Parent)
                .fill(fade_c(theme.background))
                .radius(48.0)
                .border(0.0, Color::TRANSPARENT)
                .padding(32.0),
            Style::Nothing => Rectangle::new()
                .width(Size::Parent)
                .height(Size::Parent)
                .fill(fade_c(hex("#0e0e0e")))
                .radius(32.0)
                .border(1.0, fade_c(hex("#2a2a2a")))
                .padding(32.0),
            Style::MacOs => Rectangle::new()
                .width(Size::Parent)
                .height(Size::Parent)
                .fill(fade_c(theme.background))
                .radius(34.0)
                .border(1.0, fade_c(theme.border))
                .padding(28.0),
            Style::Rams => Rectangle::new()
                .width(Size::Parent)
                .height(Size::Parent)
                .fill(fade_c(theme.background))
                .radius(4.0)
                .border(1.0, fade_c(theme.border))
                .padding(0.0),
            _ => Rectangle::new()
                .width(Size::Parent)
                .height(Size::Parent)
                .fill(fade_c(theme.surface.with_alpha(0.96)))
                .radius(theme.radius)
                .border(1.0, fade_c(theme.border))
                .padding(PAD),
        }
    }

    /// The card as a declarative tree: request context on top, the
    /// password field under it, the action row pinned to the bottom. Built
    /// per paint — the panel's state (request, error, busy) is what
    /// persists, not the nodes. [`AuthPanel::field_rect`] walks this same
    /// tree, so the hit area can never drift from what's on screen.
    fn card_tree(&self) -> Rectangle<'_> {
        let theme = &self.theme;
        let outer = match theme.style {
            Style::Material => self.outer_material(theme),
            Style::Nothing => self.outer_nothing(theme),
            Style::MacOs => self.outer_macos(theme),
            Style::Rams => self.outer_rams(theme),
            _ => self.outer_legacy(theme),
        };
        let shell = self.shell(theme, 1.0);
        let shell = if matches!(
            theme.style,
            Style::Material | Style::MacOs | Style::Rams
        ) {
            shell.elevated()
        } else {
            shell
        };
        shell.child(outer)
    }

    /// Where the password field landed — the same tree `paint` draws,
    /// walked down to the field leaf instead of hand-measured.
    fn field_rect(&self) -> Rect {
        let root = self.card_tree();
        let content = root.place(self.card_rect());
        match self.theme.style {
            Style::MacOs => {
                // root → outer column → top group → field group → inner
                // column [user row, divider, password field].
                let outer = root.child_widget().expect("outer column");
                let groups = outer.place(content[0]);
                let top = outer.child_at(0).expect("top group");
                let tops = top.place(groups[0]);
                let group = top.child_at(2).expect("field group");
                let inner = group.child_at(0).expect("group column");
                let rects = inner.place(group.place(tops[2])[0]);
                rects[2]
            }
            Style::Rams => {
                // root → outer column [header, body] → body column
                // [content, actions] → content column → …
                let outer = root.child_widget().expect("outer column");
                let groups = outer.place(content[0]);
                let body = outer.child_at(1).expect("body");
                let inner = body.child_at(0).expect("body column");
                let rects = inner.place(body.place(groups[1])[0]);
                let content_col = inner.child_at(0).expect("content column");
                let col = content_col.place(rects[0]);
                let group = content_col.child_at(2).expect("label group");
                group.place(col[2])[1]
            }
            _ => {
                // Neutral and Nothing keep the five-child top group; the
                // Material text block nests title+body, so its field sits
                // one slot earlier.
                let outer = root.child_widget().expect("outer column");
                let groups = outer.place(content[0]);
                let top = outer.child_at(0).expect("top group");
                let idx = if matches!(self.theme.style, Style::Material) {
                    3
                } else {
                    FIELD_INDEX
                };
                top.place(groups[0])[idx]
            }
        }
    }

    /// The neutral card: context lines, the field, key hints — the
    /// original layout the default and One UI presets keep.
    fn outer_legacy(&self, theme: &Theme) -> Column<'_> {
        let (fs, fsm) = (self.font_px, self.font_small);
        // who_line builds a String — cap it now so the tree only borrows
        // from `self` (a local would die with this frame's tree).
        let who = theme.caps(&who_line(&self.req, self.selected)).into_owned();
        let mut top = Column::new()
            .gap(theme.gap)
            .child(
                Text::new(theme.caps(self.req.message.as_str()))
                    .size(fs)
                    .color(theme.text),
            )
            .child(Text::new(who).size(fsm).color(theme.text_dim))
            .child(
                Text::new(theme.caps(self.req.action_id.as_str()))
                    .size(fsm)
                    .color(theme.text_dim),
            )
            .child(Spacer::new(12.0))
            .child(Field {
                input: &self.field,
                h: FIELD_H,
            });
        // One status slot either way — the field keeps its index.
        top = top.child(
            Text::new(self.status_string(theme))
                .size(fsm)
                .color(self.status_color(theme)),
        );
        Column::new()
            .justify(Justify::SpaceBetween)
            .child(top)
            .child(
                Text::new(theme.caps(HINTS))
                    .size(fsm)
                    .color(theme.text_dim)
                    .align(Align::End),
            )
    }

    /// Material Expressive: big squircle badge, 32px headline, wrapped
    /// body, the action-id chip, the floating-label field, and the
    /// text+filled button pair from the mockup.
    fn outer_material(&self, theme: &Theme) -> Column<'_> {
        let fsm = self.font_small;
        let action = self.req.action_id.clone();
        let chip_w =
            (text::width(&action, 13.0, theme.font, Weight::Semibold) + 30.0).min(376.0);
        let top = Column::new()
            .gap(20.0)
            .child(Icon {
                side: 88.0,
                tex: self.icon,
            })
            .child(
                // The mockup hugs title→body at 10px while everything
                // else keeps the 20px rhythm.
                Column::new()
                    .gap(10.0)
                    .child(
                        Text::new("Authentication required")
                            .size(32.0)
                            .color(theme.text)
                            .weight(Weight::Heavy)
                            .font(theme.font)
                            .wrap(376.0),
                    )
                    .child(
                        Text::new(self.req.message.as_str())
                            .size(16.0)
                            .color(theme.text_dim)
                            .font(theme.font)
                            .wrap(376.0),
                    ),
            )
            .child(
                Rectangle::new()
                    .width(Size::Fixed(chip_w))
                    .height(Size::Fixed(30.0))
                    .fill(hex("#e8def8"))
                    .radius(12.0)
                    .child(
                        Text::new(action)
                            .size(13.0)
                            .color(hex("#4a4458"))
                            .weight(Weight::Semibold)
                            .font(theme.font)
                            .align(Align::Center),
                    ),
            )
            .child(Field {
                input: &self.field,
                h: 64.0,
            });
        let mut bottom = Column::new().gap(8.0).child(self.buttons(theme));
        // The mockup has no status row — only render the slot when there
        // is something to say (busy/error/extra identities).
        let status = self.status_string(theme);
        if !status.is_empty() {
            bottom = bottom
                .child(Text::new(status).size(fsm).color(self.status_color(theme)));
        }
        Column::new()
            .justify(Justify::SpaceBetween)
            .child(top)
            .child(bottom)
    }

    /// Nothing OS: dot-matrix headline over Space Mono, the boxed
    /// action row, the outlined capsule field, white/red buttons.
    fn outer_nothing(&self, theme: &Theme) -> Column<'_> {
        let fsm = self.font_small;
        let action = theme.caps(self.req.action_id.as_str()).into_owned();
        let title = Column::new()
            .child(
                Text::new("AUTH")
                    .size(38.0)
                    .color(theme.text)
                    .weight(Weight::Bold)
                    .font(theme.font_display),
            )
            .child(
                Text::new("REQUIRED")
                    .size(38.0)
                    .color(theme.text)
                    .weight(Weight::Bold)
                    .font(theme.font_display),
            );
        let top = Column::new()
            .gap(22.0)
            .child(Icon {
                side: 76.0,
                tex: self.icon,
            })
            .child(title)
            .child(
                Text::new(self.req.message.as_str())
                    .size(13.0)
                    .color(theme.text_dim)
                    .font(theme.font)
                    .wrap(376.0),
            )
            .child(KeyValueRow {
                key: "ACTION".into(),
                val: action,
                px: 11.0,
                h: 40.0,
                pad: 0.0,
                key_w: None,
                top_rule: true,
                bottom_rule: true,
                rule: hex("#555555"),
                key_color: theme.text_dim,
                val_color: theme.text,
                key_weight: Weight::Regular,
                val_weight: Weight::Regular,
            })
            .child(Field {
                input: &self.field,
                h: 56.0,
            });
        let bottom = Column::new()
            .gap(8.0)
            .child(self.buttons(theme))
            .child(
                Text::new(self.status_string(theme))
                    .size(fsm)
                    .color(self.status_color(theme)),
            );
        Column::new()
            .justify(Justify::SpaceBetween)
            .child(top)
            .child(bottom)
    }

    /// macOS Tahoe: centered stack on glass — icon, wrapped title, the
    /// two-row credential group, translucent/system-blue button pair.
    fn outer_macos(&self, theme: &Theme) -> Column<'_> {
        let fsm = self.font_small;
        let who = who_short(&self.req, self.selected);
        let top = Column::new()
            .gap(14.0)
            .align(Align::Center)
            .child(Icon {
                side: 88.0,
                tex: self.icon,
            })
            .child(
                Text::new(self.req.message.as_str())
                    .size(15.0)
                    .color(theme.text)
                    .weight(Weight::Bold)
                    .font(theme.font)
                    .wrap(324.0)
                    .align(Align::Center),
            )
            .child(
                Rectangle::new()
                    .width(Size::Parent)
                    .height(Size::Fixed(73.0))
                    .fill(theme.surface)
                    .radius(12.0)
                    .child(
                        Column::new()
                            .child(KeyValueRow {
                                key: "User Name".into(),
                                val: who,
                                px: 13.0,
                                h: 36.0,
                                pad: 14.0,
                                key_w: None,
                                top_rule: false,
                                bottom_rule: false,
                                rule: Color::TRANSPARENT,
                                key_color: theme.text,
                                val_color: theme.text,
                                key_weight: Weight::Semibold,
                                val_weight: Weight::Regular,
                            })
                            .child(
                                Rectangle::new()
                                    .width(Size::Parent)
                                    .height(Size::Fixed(1.0))
                                    .fill(hex("#0000001f")),
                            )
                            .child(Field {
                                input: &self.field,
                                h: 36.0,
                            }),
                    ),
            );
        let bottom = Column::new()
            .gap(8.0)
            .child(self.buttons(theme))
            .child(
                Text::new(self.status_string(theme))
                    .size(fsm)
                    .color(self.status_color(theme)),
            );
        Column::new()
            .justify(Justify::SpaceBetween)
            .child(top)
            .child(bottom)
    }

    /// Dieter Rams: a header bar with the orange dot, the body with the
    /// icon row, spec table, PASSWORD label, field, square buttons.
    fn outer_rams(&self, theme: &Theme) -> Column<'_> {
        let fsm = self.font_small;
        let action = self.req.action_id.clone();
        let who = who_short(&self.req, self.selected);
        let content = Column::new()
            .gap(20.0)
            .child(
                Rectangle::new()
                    .width(Size::Parent)
                    .height(Size::Fixed(120.0))
                    .child(
                        Row::new()
                            .gap(16.0)
                            .child(Icon {
                                side: 72.0,
                                tex: self.icon,
                            })
                            .child(
                                Text::new(self.req.message.as_str())
                                    .size(24.0)
                                    .color(theme.text)
                                    .weight(Weight::Medium)
                                    .font(theme.font)
                                    .wrap(304.0),
                            ),
                    ),
            )
            .child(
                Column::new()
                    .child(KeyValueRow {
                        key: "Action".into(),
                        val: action,
                        px: 13.0,
                        h: 34.0,
                        pad: 12.0,
                        key_w: Some(110.0),
                        top_rule: true,
                        bottom_rule: true,
                        rule: theme.border,
                        key_color: theme.text_dim,
                        val_color: theme.text,
                        key_weight: Weight::Semibold,
                        val_weight: Weight::Regular,
                    })
                    .child(KeyValueRow {
                        key: "User".into(),
                        val: who,
                        px: 13.0,
                        h: 34.0,
                        pad: 12.0,
                        key_w: Some(110.0),
                        top_rule: false,
                        bottom_rule: true,
                        rule: theme.border,
                        key_color: theme.text_dim,
                        val_color: theme.text,
                        key_weight: Weight::Semibold,
                        val_weight: Weight::Regular,
                    }),
            )
            .child(
                // The mockup labels the field from outside with a 6px
                // hang — nest label+field so the 20px body gap doesn't
                // swallow it.
                Column::new()
                    .gap(6.0)
                    .child(
                        Text::new("PASSWORD")
                            .size(11.0)
                            .color(theme.text_dim)
                            .weight(Weight::Bold)
                            .font(theme.font)
                            .tracking(1.5),
                    )
                    .child(Field {
                        input: &self.field,
                        h: 44.0,
                    }),
            );
        let bottom = Column::new()
            .gap(8.0)
            .child(self.buttons(theme))
            .child(
                Text::new(self.status_string(theme))
                    .size(fsm)
                    .color(self.status_color(theme)),
            );
        let body = Rectangle::new()
            .width(Size::Parent)
            .height(Size::Parent)
            .padding(24.0)
            .child(
                Column::new()
                    .justify(Justify::SpaceBetween)
                    .child(content)
                    .child(bottom),
            );
        Column::new().child(HeaderBar).child(body)
    }

    /// The action row for the mockup styles: a full-width rect holding
    /// the per-style button pair. Buttons are visual only — Enter
    /// submits, Esc cancels (the popup is keyboard-driven).
    fn buttons(&self, theme: &Theme) -> Rectangle<'_> {
        let font = theme.font;
        let (h, row) = match theme.style {
            Style::Material => {
                let cancel_w = text::width("Cancel", 16.0, font, Weight::Bold) + 56.0;
                (
                    56.0,
                    Row::new()
                        .gap(12.0)
                        .align(Align::Center)
                        .child(
                            Rectangle::new()
                                .width(Size::Fixed(cancel_w))
                                .height(Size::Fixed(56.0))
                                .radius(28.0)
                                .child(
                                    Text::new("Cancel")
                                        .size(16.0)
                                        .color(theme.accent)
                                        .weight(Weight::Bold)
                                        .font(font)
                                        .align(Align::Center),
                                ),
                        )
                        .child(
                            Rectangle::new()
                                .width(Size::Parent)
                                .height(Size::Fixed(56.0))
                                .radius(20.0)
                                .fill(theme.accent)
                                .child(
                                    Text::new("Authenticate")
                                        .size(16.0)
                                        .color(Color::WHITE)
                                        .weight(Weight::Bold)
                                        .font(font)
                                        .align(Align::Center),
                                ),
                        ),
                )
            }
            Style::Nothing => (
                52.0,
                Row::new()
                    .gap(12.0)
                    .child(
                        Rectangle::new()
                            .width(Size::Parent)
                            .height(Size::Fixed(52.0))
                            .radius(26.0)
                            .border(1.5, hex("#666666"))
                            .child(
                                Text::new("CANCEL")
                                    .size(13.0)
                                    .color(theme.text)
                                    .font(font)
                                    .align(Align::Center),
                            ),
                    )
                    .child(
                        Rectangle::new()
                            .width(Size::Parent)
                            .height(Size::Fixed(52.0))
                            .radius(26.0)
                            .fill(theme.text)
                            .child(
                                Text::new("AUTHENTICATE")
                                    .size(13.0)
                                    .color(Color::BLACK)
                                    .font(font)
                                    .align(Align::Center),
                            ),
                    ),
            ),
            Style::MacOs => (
                36.0,
                Row::new()
                    .gap(10.0)
                    .child(
                        Rectangle::new()
                            .width(Size::Parent)
                            .height(Size::Fixed(36.0))
                            .radius(18.0)
                            .fill(theme.surface)
                            .child(
                                Text::new("Cancel")
                                    .size(13.0)
                                    .color(theme.text)
                                    .weight(Weight::Semibold)
                                    .font(font)
                                    .align(Align::Center),
                            ),
                    )
                    .child(
                        Rectangle::new()
                            .width(Size::Parent)
                            .height(Size::Fixed(36.0))
                            .radius(18.0)
                            .fill(theme.accent)
                            .child(
                                Text::new("Allow")
                                    .size(13.0)
                                    .color(Color::WHITE)
                                    .weight(Weight::Semibold)
                                    .font(font)
                                    .align(Align::Center),
                            ),
                    ),
            ),
            Style::Rams => (
                44.0,
                Row::new()
                    .gap(12.0)
                    .child(
                        Rectangle::new()
                            .width(Size::Parent)
                            .height(Size::Fixed(44.0))
                            .radius(2.0)
                            .border(1.0, theme.text)
                            .child(
                                Text::new("Cancel")
                                    .size(13.0)
                                    .color(theme.text)
                                    .weight(Weight::Bold)
                                    .font(font)
                                    .align(Align::Center),
                            ),
                    )
                    .child(
                        Rectangle::new()
                            .width(Size::Parent)
                            .height(Size::Fixed(44.0))
                            .radius(2.0)
                            .fill(theme.text)
                            .child(
                                Text::new("Authenticate")
                                    .size(13.0)
                                    .color(theme.background)
                                    .weight(Weight::Bold)
                                    .font(font)
                                    .align(Align::Center),
                            ),
                    ),
            ),
            _ => (0.0, Row::new()),
        };
        Rectangle::new()
            .width(Size::Parent)
            .height(Size::Fixed(h))
            .child(row)
    }

    /// The status line's text and color: busy, the last error, the
    /// supplementary PAM/polkit message, or the selected user for the
    /// styles that show it nowhere else (Material, Nothing). The slot is
    /// always present so the layout never jumps.
    fn status(&self, theme: &Theme) -> (String, Color) {
        if self.busy {
            return (theme.caps("Checking password…").into_owned(), theme.focus());
        }
        if let Some(e) = &self.error {
            return (theme.caps(e).into_owned(), ERROR);
        }
        if let Some((text, is_error)) = self.supplement_display() {
            let color = if is_error { ERROR } else { theme.text_dim };
            return (text.to_string(), color);
        }
        if self.req.identities.len() > 1
            && matches!(theme.style, Style::Material | Style::Nothing)
        {
            return (who_short(&self.req, self.selected), theme.text_dim);
        }
        (String::new(), theme.text_dim)
    }

    /// The supplementary message: a live PAM line beats polkit's own
    /// `polkit.message` detail when that differs from the prompt.
    fn supplement_display(&self) -> Option<(&str, bool)> {
        if let Some((text, is_error)) = &self.supplement {
            return Some((text.as_str(), *is_error));
        }
        let detail = self.req.details.get("polkit.message")?;
        (!detail.is_empty() && detail != &self.req.message).then_some((detail.as_str(), false))
    }

    fn status_string(&self, theme: &Theme) -> String {
        self.status(theme).0
    }

    fn status_color(&self, theme: &Theme) -> Color {
        self.status(theme).1
    }

    /// Compose the card by drawing its tree.
    pub fn paint(&mut self, list: &mut DrawList, theme: &Theme) {
        if self.phase == Phase::Hidden || !self.configured {
            return;
        }
        self.theme = theme.clone();
        let op = self.opacity;
        let card = self.card_rect();
        // Resolve the themed icon before the tree builds — the layout
        // `Widget` trait has no store to reach into. Wanting it here also
        // queues the decode if this is the first frame that shows it.
        self.icon = self.icon_source().and_then(|key| {
            self.images.want(&key);
            self.images.get(&key)
        });
        if op <= 0.95 {
            // Fading: the card shell only — no context mid-animation.
            self.shell(theme, op).draw(list, theme, card);
            return;
        }
        let tree = self.card_tree();
        tree.draw(list, &self.theme, card);
    }

    fn prewarm(&mut self) {
        // Everything static the card can show — the first frame lands
        // without a one-frame glyph gap. Dynamic text (the request's own
        // message, typed bullets) is packed lazily and flushed per frame.
        let mut sample = String::from(
            "abcdefghijklmnopqrstuvwxyz \
             ABCDEFGHIJKLMNOPQRSTUVWXYZ 0123456789 \
             …—·•:/-_[](){}@'\"!?%+ \
             Password PASSWORD Authentication required AUTH REQUIRED \
             Action User POLKIT ACTION Checking password… Wrong password \
             Cancel Authenticate Allow CANCEL AUTHENTICATE \
             enter authenticate    esc cancel User Name",
        );
        sample.push_str(&self.req.message);
        sample.push_str(&self.req.action_id);
        sample.push_str(&who_line(&self.req, self.selected));
        for (family, weight, px) in prewarm_jobs(&self.theme, self.font_px, self.font_small) {
            text::prewarm(&mut self.ui_renderer, &sample, px, family, weight);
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

/// The exact `(family, weight, px)` jobs this card can draw — packed up
/// front so the first frame never shows a glyph gap. One sweep per
/// preset, not every weight of every face at every size.
fn prewarm_jobs(theme: &Theme, fs: f32, fsm: f32) -> Vec<(&'static str, Weight, f32)> {
    let font = theme.font;
    let display = if theme.font_display.is_empty() {
        font
    } else {
        theme.font_display
    };
    match theme.style {
        Style::Material => vec![
            (font, Weight::Heavy, 32.0),
            (font, Weight::Regular, 16.0),
            (font, Weight::Semibold, 13.0),
            (font, Weight::Semibold, 12.0),
            (font, Weight::Regular, 20.0),
            (font, Weight::Regular, 15.0),
            (font, Weight::Bold, 16.0),
            (font, Weight::Regular, fsm),
        ],
        Style::Nothing => vec![
            (display, Weight::Bold, 38.0),
            (font, Weight::Regular, 13.0),
            (font, Weight::Regular, 11.0),
            (font, Weight::Regular, 22.0),
            (font, Weight::Regular, fsm),
        ],
        Style::MacOs => vec![
            (font, Weight::Bold, 15.0),
            (font, Weight::Semibold, 13.0),
            (font, Weight::Regular, 13.0),
            (font, Weight::Regular, fsm),
        ],
        Style::Rams => vec![
            (font, Weight::Medium, 24.0),
            (font, Weight::Bold, 11.0),
            (font, Weight::Semibold, 13.0),
            (font, Weight::Bold, 13.0),
            (font, Weight::Regular, 15.0),
            (font, Weight::Regular, fs),
            (font, Weight::Regular, fsm),
        ],
        _ => vec![(font, Weight::Regular, fs), (font, Weight::Regular, fsm)],
    }
}

/// Red for the error line (the themes carry no dedicated error color).
const ERROR: Color = Color::new(0.94, 0.33, 0.31, 1.0);

/// Hex color literal at the use-site — the per-mockup extras the theme
/// tokens don't carry.
pub(crate) fn hex(s: &str) -> Color {
    Color::parse(s).unwrap()
}

/// Who the request is for: the identity polkitd offered (root or an admin).
fn who_line(req: &AuthRequest, selected: usize) -> String {
    format!("Authenticate as {}", who_short(req, selected))
}

/// Just the identity's display name — the mockup tables/rows show it
/// raw, without the neutral card's "Authenticate as" phrasing.
fn who_short(req: &AuthRequest, selected: usize) -> String {
    req.identities
        .get(selected)
        .or_else(|| req.identities.first())
        .map(|i| i.display.clone())
        .unwrap_or_else(|| "root".to_string())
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

/// The password field as a tree leaf: a fixed-height slot the layout
/// positions; the field's own state (caret, focus, value) stays in the
/// panel — the tree only borrows it for the frame.
pub(crate) struct Field<'a> {
    pub(crate) input: &'a TextInput,
    pub(crate) h: f32,
}

impl Widget for Field<'_> {
    fn width(&self) -> Size {
        Size::Parent
    }
    fn height(&self) -> Size {
        Size::Fixed(self.h)
    }
    fn draw(&self, list: &mut DrawList, theme: &Theme, area: Rect) {
        self.input.paint(list, theme, area);
    }
}

/// A `key …… value` line: Nothing's boxed action row, macOS's user
/// row, Rams's spec-table row — one widget, three fittings.
struct KeyValueRow {
    key: String,
    val: String,
    px: f32,
    h: f32,
    pad: f32,
    /// Some(x): the value starts at `area.x + x` (aligned column);
    /// None: the value is flush right.
    key_w: Option<f32>,
    top_rule: bool,
    bottom_rule: bool,
    rule: Color,
    key_color: Color,
    val_color: Color,
    key_weight: Weight,
    val_weight: Weight,
}

impl Widget for KeyValueRow {
    fn width(&self) -> Size {
        Size::Parent
    }
    fn height(&self) -> Size {
        Size::Fixed(self.h)
    }
    fn draw(&self, list: &mut DrawList, theme: &Theme, area: Rect) {
        if self.top_rule {
            list.fill_rect(Rect::new(area.x, area.y, area.w, 1.0), self.rule, 0.0);
        }
        if self.bottom_rule {
            list.fill_rect(
                Rect::new(area.x, area.y + area.h - 1.0, area.w, 1.0),
                self.rule,
                0.0,
            );
        }
        let y = area.y + (area.h - self.px * 1.25).max(0.0) * 0.5;
        text::draw(
            list,
            &self.key,
            area.x + self.pad,
            y,
            self.px,
            self.key_color,
            theme.font,
            self.key_weight,
        );
        match self.key_w {
            Some(x) => text::draw(
                list,
                &self.val,
                area.x + x,
                y,
                self.px,
                self.val_color,
                theme.font,
                self.val_weight,
            ),
            None => {
                let vw = text::width(&self.val, self.px, theme.font, self.val_weight);
                let vx = (area.x + area.w - self.pad - vw).max(area.x + self.pad);
                text::draw(
                    list,
                    &self.val,
                    vx,
                    y,
                    self.px,
                    self.val_color,
                    theme.font,
                    self.val_weight,
                );
            }
        }
    }
}

/// Rams's full-bleed header bar: POLKIT, the orange signal dot, a
/// hairline underneath.
struct HeaderBar;

impl Widget for HeaderBar {
    fn width(&self) -> Size {
        Size::Parent
    }
    fn height(&self) -> Size {
        Size::Fixed(32.0)
    }
    fn draw(&self, list: &mut DrawList, theme: &Theme, area: Rect) {
        let y = area.y + (area.h - 11.0 * 1.25).max(0.0) * 0.5;
        text::draw(
            list,
            "POLKIT",
            area.x + 16.0,
            y,
            11.0,
            theme.text_dim,
            theme.font,
            Weight::Bold,
        );
        list.fill_rect(
            Rect::new(
                area.x + area.w - 24.0,
                area.y + (area.h - 8.0) * 0.5,
                8.0,
                8.0,
            ),
            theme.accent,
            4.0,
        );
        list.fill_rect(
            Rect::new(area.x, area.y + area.h - 1.0, area.w, 1.0),
            theme.border,
            0.0,
        );
    }
}

/// The card's icon, per preset — drawn from primitives so no icon font
/// is involved: Material's squircle+badge, Nothing's outlined circle
/// with the red dot, macOS's gray tile, Rams's paper tile.
///
/// When the dialog's own `Icon=` has decoded, it lands on top of that
/// backdrop; until then (or when polkitd named no icon) the art stands
/// alone.
struct Icon {
    side: f32,
    tex: Option<(raven_gfx::TextureId, f32)>,
}

impl Widget for Icon {
    fn width(&self) -> Size {
        Size::Fixed(self.side)
    }
    fn height(&self) -> Size {
        Size::Fixed(self.side)
    }
    fn draw(&self, list: &mut DrawList, theme: &Theme, area: Rect) {
        let s = self.side.min(area.w).min(area.h);
        let (x, y) = (area.x, area.y);
        let (cx, cy) = (x + s * 0.5, y + s * 0.5);
        match theme.style {
            Style::Material => {
                // Mockup: organic #D0BCFF blob with the stroked suitcase,
                // the credential badge hanging at right:0 bottom:-2 of the
                // 96px container (so it overhangs the 88px blob by 8/2).
                list.fill_rect(Rect::new(x, y, s, s), hex("#d0bcff"), s * 0.45);
                suitcase(list, cx, cy, s * 0.5, hex("#381e72"));
                let bs = 36.0;
                let bx = x + s - bs + 8.0;
                let by = y + s - bs + 2.0;
                list.fill_rect(Rect::new(bx, by, bs, bs), theme.background, bs * 0.5);
                list.fill_rect(
                    Rect::new(bx + 4.0, by + 4.0, bs - 8.0, bs - 8.0),
                    theme.accent,
                    (bs - 8.0) * 0.5,
                );
                lock(list, bx + 10.0, by + 10.0, 16.0, Color::WHITE);
            }
            Style::Nothing => {
                // White outlined circle, the red dot top-right.
                list.stroke_rect(
                    Rect::new(x + 2.0, y + 2.0, s - 4.0, s - 4.0),
                    theme.text,
                    s * 0.5,
                    2.0,
                );
                list.fill_rect(
                    Rect::new(x + s - 18.0, y + 6.0, 12.0, 12.0),
                    hex("#d71921"),
                    6.0,
                );
            }
            Style::MacOs => {
                list.fill_rect(Rect::new(x, y, s, s), hex("#6e6e73"), s * 0.24);
                laptop(list, cx, cy - s * 0.04, s * 0.36, Color::WHITE);
            }
            Style::Rams => {
                list.fill_rect(Rect::new(x, y, s, s), theme.surface, 4.0);
                list.stroke_rect(
                    Rect::new(x + 0.5, y + 0.5, s - 1.0, s - 1.0),
                    hex("#c9c6bc"),
                    4.0,
                    1.0,
                );
                list.fill_rect(
                    Rect::new(x + s - 16.0, y + 6.0, 10.0, 10.0),
                    theme.accent,
                    5.0,
                );
            }
            _ => {}
        }
        // The dialog's own themed icon, when it has decoded.
        if let Some((tex, aspect)) = self.tex {
            let inset = s * 0.18;
            Image::new(tex, aspect)
                .fit(Fit::Contain)
                .paint(list, Rect::new(x + inset, y + inset, s - 2.0 * inset, s - 2.0 * inset));
        }
    }
}

/// A laptop glyph from two rounded rects (screen + base).
fn laptop(list: &mut DrawList, cx: f32, cy: f32, w: f32, c: Color) {
    let sw = w;
    let sh = w * 0.62;
    list.fill_rect(Rect::new(cx - sw * 0.5, cy - sh * 0.75, sw, sh), c, 3.0);
    list.fill_rect(
        Rect::new(cx - sw * 0.62, cy + sh * 0.45, sw * 1.24, sh * 0.18),
        c,
        sh * 0.09,
    );
}

/// The Material mockup's trunk/suitcase: a stroked 24-unit viewBox —
/// lid arc over the body, a latch dot and a handle line — scaled to `w`.
fn suitcase(list: &mut DrawList, cx: f32, cy: f32, w: f32, c: Color) {
    let k = w / 24.0;
    let sw = 1.6 * k;
    let px = |v: f32| cx + (v - 12.0) * k;
    let py = |v: f32| cy + (v - 12.0) * k;
    // Lid: rounded top over the body's top edge (their strokes coincide).
    list.stroke_rect(
        Rect::new(px(5.0), py(4.5), 14.0 * k, 8.5 * k),
        c,
        2.0 * k,
        sw,
    );
    // Body.
    list.stroke_rect(
        Rect::new(px(3.0), py(13.0), 18.0 * k, 7.0 * k),
        c,
        2.0 * k,
        sw,
    );
    // Latch dot + handle line.
    list.fill_rect(
        Rect::new(px(7.5) - 0.6 * k, py(16.5) - 0.6 * k, 1.2 * k, 1.2 * k),
        c,
        0.6 * k,
    );
    list.fill_rect(
        Rect::new(px(12.0), py(16.5) - 0.8 * k, 5.0 * k, 1.6 * k),
        c,
        0.0,
    );
}

/// A padlock: stroked shackle arc, then the body over its bottom.
pub(crate) fn lock(list: &mut DrawList, bx: f32, by: f32, bs: f32, c: Color) {
    let lw = bs * 0.34;
    let lx = bx + (bs - lw) * 0.5;
    let body_y = by + bs * 0.46;
    let sh_h = bs * 0.30;
    list.stroke_rect(
        Rect::new(lx + lw * 0.17, body_y - sh_h, lw * 0.66, sh_h * 1.4),
        c,
        lw * 0.33,
        2.0,
    );
    list.fill_rect(Rect::new(lx, body_y, lw, bs * 0.34), c, 2.0);
}

fn fade(c: Color, opacity: f32) -> Color {
    c.with_alpha(c.a * opacity)
}
