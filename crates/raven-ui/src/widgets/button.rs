//! Button widget: hover/press states, click detection, per-style paint.

use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_gfx::DrawList;

use super::{Key, Ui};
use crate::text;
use crate::theme::{Style, Theme};

/// Visual weight of a button — filled (primary), outlined (secondary),
/// or bare text (tertiary/cancel).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Filled,
    Outlined,
    Text,
}

pub struct Button {
    pub id: u64,
    pub label: String,
    pub kind: ButtonKind,
    pub enabled: bool,
    hovered: bool,
    pressed_look: bool,
}

impl Button {
    pub fn new(id: u64, label: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            kind: ButtonKind::Filled,
            enabled: true,
            hovered: false,
            pressed_look: false,
        }
    }

    pub fn kind(mut self, kind: ButtonKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn outlined(id: u64, label: impl Into<String>) -> Self {
        Self::new(id, label).kind(ButtonKind::Outlined)
    }

    pub fn text(id: u64, label: impl Into<String>) -> Self {
        Self::new(id, label).kind(ButtonKind::Text)
    }

    /// Returns true on click (press + release over the button).
    pub fn interact(&mut self, ui: &mut Ui, rect: Rect) -> bool {
        if !self.enabled {
            self.hovered = false;
            self.pressed_look = false;
            return false;
        }
        self.hovered = ui.hovered(rect);
        let capturing = ui.capture(self.id, rect);
        self.pressed_look = capturing && ui.held;
        ui.click(self.id, rect) && self.hovered
    }

    /// Returns true on click, or when `confirm` is pressed while hovered.
    pub fn interact_with_key(&mut self, ui: &mut Ui, rect: Rect, confirm: Key) -> bool {
        let clicked = self.interact(ui, rect);
        clicked || (self.enabled && self.hovered && ui.key_pressed(confirm))
    }

    pub fn paint(&self, list: &mut DrawList, theme: &Theme, rect: Rect) {
        match theme.style {
            Style::Material => self.paint_material(list, theme, rect),
            Style::Nothing => self.paint_nothing(list, theme, rect),
            Style::MacOs => self.paint_macos(list, theme, rect),
            Style::Rams => self.paint_rams(list, theme, rect),
            _ => self.paint_default(list, theme, rect),
        }
    }

    /// Preset-neutral: surface fill, small-corner token, accent border on hover.
    fn paint_default(&self, list: &mut DrawList, theme: &Theme, rect: Rect) {
        let (bg, border, text_color) = match self.kind {
            ButtonKind::Filled => {
                let bg = if self.pressed_look {
                    theme.accent.with_alpha(0.8)
                } else {
                    theme.accent
                };
                (bg, Color::TRANSPARENT, Color::WHITE)
            }
            ButtonKind::Outlined => {
                let bg = if self.hovered {
                    theme.surface_hover
                } else {
                    Color::TRANSPARENT
                };
                let border = if self.hovered {
                    theme.accent.with_alpha(0.6)
                } else {
                    theme.border
                };
                (bg, border, theme.text)
            }
            ButtonKind::Text => {
                let bg = if self.hovered {
                    theme.surface_hover
                } else {
                    Color::TRANSPARENT
                };
                (bg, Color::TRANSPARENT, theme.focus())
            }
        };
        self.draw(list, theme, rect, bg, 1.0, border, text_color, theme.radius_small);
    }

    /// M3 filled/outlined pill: radius 28/16, accent fill or outline,
    /// 14px Semibold label.
    fn paint_material(&self, list: &mut DrawList, theme: &Theme, rect: Rect) {
        let radius = match self.kind {
            ButtonKind::Filled => 28.0,
            _ => 16.0,
        };
        let (bg, border, text_color) = match self.kind {
            ButtonKind::Filled => {
                let bg = if self.pressed_look {
                    theme.accent.with_alpha(0.85)
                } else if self.hovered {
                    theme.accent.with_alpha(0.92)
                } else {
                    theme.accent
                };
                (bg, Color::TRANSPARENT, Color::WHITE)
            }
            ButtonKind::Outlined => {
                let bg = if self.hovered {
                    theme.accent.with_alpha(0.08)
                } else {
                    Color::TRANSPARENT
                };
                (bg, theme.accent, theme.accent)
            }
            ButtonKind::Text => {
                let bg = if self.hovered {
                    theme.accent.with_alpha(0.08)
                } else {
                    Color::TRANSPARENT
                };
                (bg, Color::TRANSPARENT, theme.accent)
            }
        };
        self.draw(list, theme, rect, bg, 1.0, border, text_color, radius);
    }

    /// Nothing: outlined capsule (1.5px white border) or filled white,
    /// uppercase Space Mono, radius 26.
    fn paint_nothing(&self, list: &mut DrawList, theme: &Theme, rect: Rect) {
        let (bg, border, text_color) = match self.kind {
            ButtonKind::Filled => {
                let bg = if self.pressed_look {
                    Color::from_hex(0xcccccc)
                } else if self.hovered {
                    Color::from_hex(0xe6e6e6)
                } else {
                    Color::WHITE
                };
                (bg, Color::TRANSPARENT, Color::BLACK)
            }
            ButtonKind::Outlined => {
                let bg = if self.hovered {
                    Color::new(1.0, 1.0, 1.0, 0.08)
                } else {
                    Color::TRANSPARENT
                };
                let border = if self.hovered {
                    Color::WHITE
                } else {
                    Color::from_hex(0x666666)
                };
                (bg, border, theme.text)
            }
            ButtonKind::Text => {
                let bg = if self.hovered {
                    Color::new(1.0, 1.0, 1.0, 0.08)
                } else {
                    Color::TRANSPARENT
                };
                (bg, Color::TRANSPARENT, theme.text_dim)
            }
        };
        let label = theme.caps(&self.label).into_owned();
        self.draw(list, theme, rect, bg, 1.5, border, text_color, 26.0);
        // Capsule label with caps applied — redraw since draw() used raw label.
        let px = theme.font_size;
        let tw = text::width(&label, px, theme.font, text::Weight::Bold);
        let tx = rect.x + (rect.w - tw).max(0.0) * 0.5;
        let ty = rect.y + (rect.h - px * 1.2).max(0.0) * 0.5;
        text::draw(list, &label, tx, ty, px, text_color, theme.font, text::Weight::Bold);
    }

    /// macOS: rounded rect, radius 18, system blue fill for primary,
    /// surface fill for secondary.
    fn paint_macos(&self, list: &mut DrawList, theme: &Theme, rect: Rect) {
        let (bg, border, text_color) = match self.kind {
            ButtonKind::Filled => {
                let bg = if self.pressed_look {
                    theme.accent.with_alpha(0.8)
                } else {
                    theme.accent
                };
                (bg, Color::TRANSPARENT, Color::WHITE)
            }
            ButtonKind::Outlined | ButtonKind::Text => {
                let bg = if self.hovered {
                    theme.surface_hover
                } else {
                    theme.surface
                };
                (bg, Color::TRANSPARENT, theme.text)
            }
        };
        self.draw(list, theme, rect, bg, 1.0, border, text_color, 18.0);
    }

    /// Rams: minimal, radius 2, hairline border, orange accent dot on hover.
    fn paint_rams(&self, list: &mut DrawList, theme: &Theme, rect: Rect) {
        let (bg, border, text_color) = match self.kind {
            ButtonKind::Filled => {
                let bg = if self.pressed_look {
                    theme.text.with_alpha(0.85)
                } else {
                    theme.text
                };
                (bg, Color::TRANSPARENT, theme.background)
            }
            ButtonKind::Outlined => {
                let bg = if self.hovered {
                    theme.surface_hover
                } else {
                    Color::TRANSPARENT
                };
                (bg, theme.border, theme.text)
            }
            ButtonKind::Text => {
                let bg = if self.hovered {
                    theme.surface_hover
                } else {
                    Color::TRANSPARENT
                };
                (bg, Color::TRANSPARENT, theme.text)
            }
        };
        self.draw(list, theme, rect, bg, 1.0, border, text_color, 2.0);
    }

    /// Shared drawing: panel + centered label.
    fn draw(
        &self,
        list: &mut DrawList,
        theme: &Theme,
        rect: Rect,
        bg: Color,
        border_width: f32,
        border: Color,
        text_color: Color,
        radius: f32,
    ) {
        let border_w = if border.a > 0.0 { border_width } else { 0.0 };
        list.panel(rect, bg, radius, border_w, border, None);
        if !self.enabled {
            list.fill_rect(rect, theme.background.with_alpha(0.4), radius);
        }
        let px = theme.font_size;
        let tw = text::width(&self.label, px, theme.font, text::Weight::Regular);
        let tx = rect.x + (rect.w - tw).max(0.0) * 0.5;
        let ty = rect.y + (rect.h - px * 1.2).max(0.0) * 0.5;
        let color = if self.enabled { text_color } else { theme.text_dim };
        text::draw(
            list,
            &self.label,
            tx,
            ty,
            px,
            color,
            theme.font,
            text::Weight::Regular,
        );
    }
}

/// A small square icon-button (used for close controls pre-text): draws a
/// bordered square; the caller draws any glyph on top.
pub fn icon_button_bg(list: &mut DrawList, theme: &Theme, rect: Rect, hovered: bool) {
    let bg = if hovered {
        theme.surface_hover
    } else {
        Color::TRANSPARENT
    };
    list.panel(rect, bg, theme.radius_small, 1.0, theme.border, None);
}
