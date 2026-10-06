//! Progress bar / spinner — a pill track whose radius follows its height.

use raven_core::geometry::Rect;
use raven_gfx::DrawList;

use crate::theme::Theme;

pub struct ProgressBar {
    pub value: f32,
    /// Track thickness in px; the radius is always half of it (a pill).
    pub height: f32,
}

impl ProgressBar {
    pub fn new(value: f32) -> Self {
        Self {
            value: value.clamp(0.0, 1.0),
            height: 6.0,
        }
    }

    pub fn set(&mut self, value: f32) {
        self.value = value.clamp(0.0, 1.0);
    }

    pub fn paint(&self, list: &mut DrawList, theme: &Theme, rect: Rect) {
        let h = self.height.max(2.0);
        let r = h * 0.5;
        let track = Rect::new(rect.x, rect.y + rect.h * 0.5 - h * 0.5, rect.w, h);
        list.fill_rect(track, theme.surface_active, r);
        if self.value > 0.0 {
            let filled = Rect::new(track.x, track.y, track.w * self.value, track.h);
            list.fill_rect(filled, theme.accent, r);
        }
    }
}
