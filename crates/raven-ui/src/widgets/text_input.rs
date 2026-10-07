//! Text field: amane-style — the widget owns its value, the `Ui` owns the
//! focus slot. Click to focus, click away or Esc to blur.

use raven_core::geometry::Rect;
use raven_gfx::DrawList;

use super::{Key, Ui};
use crate::text;
use crate::theme::Theme;

/// What happened during `interact` this frame. `Blurred` also means the
/// field consumed the Escape key (so the surface must not close).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldEvent {
    None,
    Changed,
    Blurred,
    Submitted,
}

pub struct TextInput {
    pub id: u64,
    placeholder: String,
    radius: f32,
    text: String,
    cursor: usize,
    /// Password mode: the value stays real (submit sends it), the paint
    /// shows one bullet per character.
    secret: bool,
    /// Mirror of `ui.is_focused(self.id)`, refreshed at the end of every
    /// `interact` so `paint` can read it without the `Ui`.
    focused: bool,
}

impl TextInput {
    pub fn new(id: u64) -> Self {
        Self {
            id,
            placeholder: String::new(),
            radius: 0.0,
            text: String::new(),
            cursor: 0,
            secret: false,
            focused: false,
        }
    }

    pub fn placeholder(mut self, p: &str) -> Self {
        self.placeholder = p.into();
        self
    }

    pub fn radius(mut self, r: f32) -> Self {
        self.radius = r;
        self
    }

    /// Mask the painted text with bullets (password fields).
    pub fn secret(mut self) -> Self {
        self.secret = true;
        self
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn set_text(&mut self, value: &str) {
        self.text = value.into();
        self.cursor = value.chars().count();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    pub fn focused(&self) -> bool {
        self.focused
    }

    /// Click-to-focus / click-away blur + keyboard editing while focused.
    pub fn interact(&mut self, ui: &mut Ui, rect: Rect) -> FieldEvent {
        let mut ev = FieldEvent::None;
        if ui.pressed() {
            if rect.contains(ui.pointer) {
                ui.focus(self.id);
            } else if ui.is_focused(self.id) {
                ui.blur();
                ev = FieldEvent::Blurred;
            }
        }

        if ui.is_focused(self.id) {
            let mut escaped = false;
            let mut submitted = false;
            for key in ui.keys() {
                match key {
                    Key::Char(c) => {
                        let byte = char_byte(&self.text, self.cursor);
                        self.text.insert(byte, *c);
                        self.cursor += 1;
                        ev = FieldEvent::Changed;
                    }
                    Key::Backspace => {
                        if self.cursor > 0 {
                            let start = char_byte(&self.text, self.cursor - 1);
                            self.text.remove(start);
                            self.cursor -= 1;
                            ev = FieldEvent::Changed;
                        }
                    }
                    Key::ArrowLeft => self.cursor = self.cursor.saturating_sub(1),
                    Key::ArrowRight => {
                        self.cursor = (self.cursor + 1).min(self.text.chars().count())
                    }
                    Key::Enter => submitted = true,
                    Key::Escape => escaped = true,
                    _ => {}
                }
            }
            if escaped {
                ui.blur();
                ev = FieldEvent::Blurred;
            }
            if submitted {
                ev = FieldEvent::Submitted;
            }
        }
        self.focused = ui.is_focused(self.id);
        ev
    }

    pub fn paint(&self, list: &mut DrawList, theme: &Theme, rect: Rect) {
        let border = if self.focused {
            theme.accent.with_alpha(0.5)
        } else {
            theme.border
        };
        list.panel(rect, theme.surface, self.radius, 1.0, border, None);

        let pad = 12.0;
        let px = theme.font_size;
        let line_y = rect.y + (rect.h - px * 1.2).max(0.0) * 0.5;
        if self.text.is_empty() {
            text::draw(list, &self.placeholder, rect.x + pad, line_y, px, theme.text_dim);
        } else if self.secret {
            let bullets = "•".repeat(self.text.chars().count());
            text::draw(list, &bullets, rect.x + pad, line_y, px, theme.text);
            if self.focused {
                let before = "•".repeat(self.cursor);
                let caret_x = rect.x + pad + text::width(&before, px);
                list.fill_rect(
                    Rect::new(caret_x + 1.0, line_y + 1.0, 1.5, px),
                    theme.accent,
                    0.0,
                );
            }
        } else {
            text::draw(list, &self.text, rect.x + pad, line_y, px, theme.text);
            if self.focused {
                let shown: String = self.text.chars().take(self.cursor).collect();
                let caret_x = rect.x + pad + text::width(&shown, px);
                list.fill_rect(
                    Rect::new(caret_x + 1.0, line_y + 1.0, 1.5, px),
                    theme.accent,
                    0.0,
                );
            }
        }
    }
}

fn char_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}
