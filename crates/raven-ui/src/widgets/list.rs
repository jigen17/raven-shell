//! Scrollable list: wheel scrolling with clamped offset + scrollbar look.

use raven_core::geometry::{PxRect, Rect};
use raven_gfx::DrawList;

use super::Ui;
use crate::theme::Theme;

pub struct List {
    pub id: u64,
    pub scroll: f32,
    hovered: bool,
}

impl List {
    pub fn new(id: u64) -> Self {
        Self {
            id,
            scroll: 0.0,
            hovered: false,
        }
    }

    /// Consume the frame's wheel delta when the pointer is over `rect`.
    /// `content_h` is the full scrollable height in px.
    pub fn interact(&mut self, ui: &mut Ui, rect: Rect, content_h: f32) {
        self.hovered = ui.hovered(rect);
        if self.hovered && ui.scroll != 0.0 {
            self.scroll -= ui.scroll;
        }
        let max = (content_h - rect.h).max(0.0);
        self.scroll = self.scroll.clamp(0.0, max);
    }

    /// Visible slice of the content for the current offset.
    pub fn offset(&self) -> f32 {
        self.scroll
    }

    /// Pixel clip region (in surface coordinates) for items in this list.
    pub fn clip(&self, rect: Rect) -> PxRect {
        rect.to_px()
    }

    pub fn paint_scrollbar(&self, list: &mut DrawList, theme: &Theme, rect: Rect, content_h: f32) {
        let max = (content_h - rect.h).max(0.0);
        if max <= 0.0 {
            return;
        }
        let thumb_h = (rect.h / content_h * rect.h).max(24.0);
        let travel = rect.h - thumb_h;
        let y = rect.y + travel * (self.scroll / max);
        let bar = Rect::new(rect.right() - 4.0, y, 4.0, thumb_h);
        let alpha = if self.hovered { 0.5 } else { 0.25 };
        list.fill_rect(bar, theme.text.with_alpha(alpha), 2.0);
    }
}
