//! Slider widget: drag, value callback.

use raven_core::color::Color;
use raven_core::geometry::{Point, Rect};
use raven_gfx::DrawList;

use super::Ui;
use crate::theme::Theme;

pub struct Slider {
    pub id: u64,
    pub value: f32,
    dragging: bool,
    hovered: bool,
}

impl Slider {
    pub fn new(id: u64, value: f32) -> Self {
        Self {
            id,
            value: value.clamp(0.0, 1.0),
            dragging: false,
            hovered: false,
        }
    }

    /// Returns the new value if it changed this frame.
    pub fn interact(&mut self, ui: &mut Ui, rect: Rect) -> Option<f32> {
        self.hovered = ui.hovered(rect);
        let track = Rect::new(rect.x, rect.y, rect.w, rect.h.max(4.0));

        if ui.pressed() && self.hovered && ui.capture(self.id, track) {
            self.dragging = true;
        }
        if ui.released() {
            let _ = ui.click(self.id, track);
            self.dragging = false;
        }

        if self.dragging {
            let t = ((ui.pointer.x - track.x) / track.w).clamp(0.0, 1.0);
            if (t - self.value).abs() > 0.001 {
                self.value = t;
                return Some(t);
            }
        }
        None
    }

    pub fn paint(&self, list: &mut DrawList, theme: &Theme, rect: Rect) {
        let knob = 14.0;
        let track = Rect::new(rect.x, rect.y + rect.h * 0.5 - 3.0, rect.w, 6.0);
        list.fill_rect(track, theme.surface_active, 3.0);

        let filled = Rect::new(track.x, track.y, track.w * self.value, track.h);
        list.fill_rect(filled, theme.accent, 3.0);

        let cx = rect.x + rect.w * self.value;
        let center = Point::new(cx, rect.y + rect.h * 0.5);
        let knob_rect = Rect::new(
            center.x - knob * 0.5,
            center.y - knob * 0.5,
            knob,
            knob,
        );
        let knob_fill = if self.dragging || self.hovered {
            Color::WHITE
        } else {
            theme.text
        };
        list.fill_rect(knob_rect, knob_fill, knob * 0.5);
    }
}
