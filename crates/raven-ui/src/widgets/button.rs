//! Button widget: hover/press states, click detection.

use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_gfx::DrawList;

use super::{Key, Ui};
use crate::text;
use crate::theme::Theme;

pub struct Button {
    pub id: u64,
    pub label: String,
    pub enabled: bool,
    hovered: bool,
    pressed_look: bool,
}

impl Button {
    pub fn new(id: u64, label: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            enabled: true,
            hovered: false,
            pressed_look: false,
        }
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
        let bg = if self.pressed_look {
            theme.surface_active
        } else if self.hovered {
            theme.surface_hover
        } else {
            theme.surface
        };
        let border = if self.hovered {
            theme.accent.with_alpha(0.6)
        } else {
            theme.border
        };
        list.panel(
            rect,
            bg,
            theme.radius_small,
            1.0,
            border,
            None,
        );
        if !self.enabled {
            list.fill_rect(rect, theme.background.with_alpha(0.4), theme.radius_small);
        }
        let px = theme.font_size;
        let tw = text::width(&self.label, px, theme.font, text::Weight::Regular);
        let tx = rect.x + (rect.w - tw).max(0.0) * 0.5;
        let ty = rect.y + (rect.h - px * 1.2).max(0.0) * 0.5;
        let color = if self.enabled { theme.text } else { theme.text_dim };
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
