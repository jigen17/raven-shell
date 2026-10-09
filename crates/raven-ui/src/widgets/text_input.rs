//! Text field: amane-style — the widget owns its value, the `Ui` owns the
//! focus slot. Click to focus, click away or Esc to blur.

use raven_core::geometry::Rect;
use raven_gfx::DrawList;

use super::{Key, Ui};
use crate::text;
use crate::theme::Theme;

/// Horizontal inset shared by the neutral field paint.
const PAD_X: f32 = 12.0;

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

    /// Swap the hint after construction (the auth panel drops it for
    /// presets that label the field from the card tree instead).
    pub fn set_placeholder(&mut self, p: &str) {
        self.placeholder = p.into();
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

    /// Toggle echoing of the typed text — PAM's `ECHO_ON` prompts show
    /// what the user types, `ECHO_OFF` (the usual password) masks it.
    pub fn set_secret(&mut self, secret: bool) {
        self.secret = secret;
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
        match theme.style {
            crate::theme::Style::Material => self.paint_material(list, theme, rect),
            crate::theme::Style::Nothing => self.paint_nothing(list, theme, rect),
            crate::theme::Style::MacOs => self.paint_macos(list, theme, rect),
            crate::theme::Style::Rams => self.paint_rams(list, theme, rect),
            _ => self.paint_default(list, theme, rect),
        }
    }

    /// The preset-neutral box: filled surface, small-corner token, the
    /// focus ring flipping the border to the accent.
    fn paint_default(&self, list: &mut DrawList, theme: &Theme, rect: Rect) {
        // An unset radius defers to the preset's small-corner token.
        let radius = if self.radius > 0.0 {
            self.radius
        } else {
            theme.radius_small
        };
        let border = if self.focused {
            theme.focus_soft()
        } else {
            theme.border
        };
        list.panel(rect, theme.surface, radius, 1.0, border, None);

        let px = theme.font_size;
        let line_y = rect.y + (rect.h - px * 1.2).max(0.0) * 0.5;
        let x = rect.x + PAD_X;
        if self.text.is_empty() {
            text::draw(
                list,
                &self.placeholder,
                x,
                line_y,
                px,
                theme.text_dim,
                theme.font,
                text::Weight::Regular,
            );
        } else if self.secret {
            self.draw_secret(list, theme, x, line_y, px, theme.text);
        } else {
            text::draw(
                list,
                &self.text,
                x,
                line_y,
                px,
                theme.text,
                theme.font,
                text::Weight::Regular,
            );
            if self.focused {
                let shown: String = self.text.chars().take(self.cursor).collect();
                self.draw_caret(list, theme, x + text::width(&shown, px, theme.font, text::Weight::Regular), line_y, px);
            }
        }
    }

    /// M3 filled field, copied from the mockup: `h64 · radius 28 ·
    /// #ECE6F0 · padding 0 24 · border-bottom 2px accent`, with the 12/600
    /// accent label stacked over the 20px 4px-tracked value. The pair
    /// reads as one centered block; empty, the label sits where the value
    /// will (nothing is ever horizontally centered).
    fn paint_material(&self, list: &mut DrawList, theme: &Theme, rect: Rect) {
        list.fill_rect(rect, theme.surface_hover, 28.0);
        let font = theme.font;
        if rect.h >= 56.0 {
            const TRACK: f32 = 4.0;
            let (label_h, value_h) = (12.0 * 1.25, 20.0 * 1.25);
            if self.text.is_empty() {
                let y = rect.y + (rect.h - label_h) * 0.5;
                text::draw(
                    list,
                    &self.placeholder,
                    rect.x + 24.0,
                    y,
                    12.0,
                    theme.accent,
                    font,
                    text::Weight::Semibold,
                );
            } else {
                let y0 = rect.y + ((rect.h - (label_h + value_h)) * 0.5).max(0.0);
                text::draw(
                    list,
                    &self.placeholder,
                    rect.x + 24.0,
                    y0,
                    12.0,
                    theme.accent,
                    font,
                    text::Weight::Semibold,
                );
                let vy = y0 + label_h;
                let shown: String = if self.secret {
                    "•".repeat(self.text.chars().count())
                } else {
                    self.text.clone()
                };
                let vw = text::width_tracked(&shown, 20.0, font, text::Weight::Regular, TRACK);
                text::draw_tracked(
                    list,
                    &shown,
                    rect.x + 24.0,
                    vy,
                    20.0,
                    theme.text,
                    font,
                    text::Weight::Regular,
                    TRACK,
                );
                if self.focused {
                    self.draw_caret(list, theme, rect.x + 24.0 + vw, vy, 20.0);
                }
            }
        } else {
            // Short rects (a search bar) fall back to a single line.
            let line_y = rect.y + (rect.h - 15.0 * 1.2).max(0.0) * 0.5;
            if self.text.is_empty() {
                text::draw(
                    list,
                    &self.placeholder,
                    rect.x + 20.0,
                    line_y,
                    15.0,
                    theme.text_dim,
                    font,
                    text::Weight::Regular,
                );
            } else {
                self.draw_value(list, theme, rect.x + 20.0, line_y, 15.0);
            }
        }
        // The underline: accent when focused, a softer tint at rest.
        let under = if self.focused {
            theme.accent
        } else {
            theme.accent.with_alpha(0.45)
        };
        list.fill_rect(
            Rect::new(rect.x, rect.y + rect.h - 2.0, rect.w, 2.0),
            under,
            0.0,
        );
    }

    /// Nothing's outlined capsule, per the mockup: 1.5px white pill,
    /// tracked `PASSWORD` left (11px ls1 grey), the value right in the
    /// display face at 22px ls5.
    fn paint_nothing(&self, list: &mut DrawList, theme: &Theme, rect: Rect) {
        list.stroke_rect(rect, theme.text, 28.0, 1.5);
        let cy = rect.y + (rect.h - 11.0 * 1.25).max(0.0) * 0.5;
        let label = theme.caps(&self.placeholder);
        let lw = text::width_tracked(&label, 11.0, theme.font, text::Weight::Regular, 1.0);
        text::draw_tracked(
            list,
            &label,
            rect.x + 22.0,
            cy,
            11.0,
            theme.text_dim,
            theme.font,
            text::Weight::Regular,
            1.0,
        );
        if !self.text.is_empty() {
            let shown: String = if self.secret {
                "•".repeat(self.text.chars().count())
            } else {
                self.text.clone()
            };
            let vfont = if theme.font_display.is_empty() {
                theme.font
            } else {
                theme.font_display
            };
            const VS: f32 = 22.0;
            const TRACK: f32 = 5.0;
            let right = rect.x + rect.w - 22.0;
            let vw = text::width_tracked(&shown, VS, vfont, text::Weight::Bold, TRACK);
            let vx = (right - vw).max(rect.x + 22.0 + lw + 8.0);
            text::draw_tracked(
                list,
                &shown,
                vx,
                cy,
                VS,
                theme.text,
                vfont,
                text::Weight::Bold,
                TRACK,
            );
            if self.focused {
                self.draw_caret(list, theme, vx + vw, cy, VS);
            }
        }
    }

    /// macOS: the group container lives in the card tree — this draws
    /// only the row's contents: `Password` left, the 2px-tracked value
    /// flush right, both at 13px.
    fn paint_macos(&self, list: &mut DrawList, theme: &Theme, rect: Rect) {
        let px = 13.0;
        const TRACK: f32 = 2.0;
        let cy = rect.y + (rect.h - px * 1.25).max(0.0) * 0.5;
        text::draw(
            list,
            &self.placeholder,
            rect.x + 14.0,
            cy,
            px,
            theme.text,
            theme.font,
            text::Weight::Semibold,
        );
        let right = rect.x + rect.w - 14.0;
        if !self.text.is_empty() {
            let shown: String = if self.secret {
                "•".repeat(self.text.chars().count())
            } else {
                self.text.clone()
            };
            let vw = text::width_tracked(&shown, px, theme.font, text::Weight::Regular, TRACK);
            let vx = (right - vw).max(rect.x + 14.0);
            text::draw_tracked(
                list,
                &shown,
                vx,
                cy,
                px,
                theme.text,
                theme.font,
                text::Weight::Regular,
                TRACK,
            );
            if self.focused {
                self.draw_caret(list, theme, vx + vw, cy, px);
            }
        }
    }

    /// Rams: the Braun spec-sheet box — `#F7F5F0` fill, the stronger grey
    /// hairline, 2px corners, an 18px 4px-tracked value at 14px inset
    /// (the PASSWORD label lives outside the box, in the card tree).
    fn paint_rams(&self, list: &mut DrawList, theme: &Theme, rect: Rect) {
        let border = if self.focused {
            theme.accent
        } else {
            rams_field_border()
        };
        list.panel(rect, theme.surface, 2.0, 1.0, border, None);
        const PX: f32 = 18.0;
        const TRACK: f32 = 4.0;
        let line_y = rect.y + (rect.h - PX * 1.25).max(0.0) * 0.5;
        if self.text.is_empty() {
            text::draw(
                list,
                &self.placeholder,
                rect.x + 14.0,
                line_y,
                PX,
                theme.text_dim,
                theme.font,
                text::Weight::Regular,
            );
        } else {
            let shown: String = if self.secret {
                "•".repeat(self.text.chars().count())
            } else {
                self.text.clone()
            };
            let x = rect.x + 14.0;
            let vw = text::width_tracked(&shown, PX, theme.font, text::Weight::Regular, TRACK);
            text::draw_tracked(
                list,
                &shown,
                x,
                line_y,
                PX,
                theme.text,
                theme.font,
                text::Weight::Regular,
                TRACK,
            );
            if self.focused {
                self.draw_caret(list, theme, x + vw, line_y, PX);
            }
        }
    }

    /// Shared value renderer for the styled fields: bullets in secret
    /// mode, plain text otherwise, with the caret when focused.
    fn draw_value(&self, list: &mut DrawList, theme: &Theme, x: f32, y: f32, px: f32) {
        if self.text.is_empty() {
            return;
        }
        self.draw_secret_or_plain(list, theme, x, y, px);
    }

    fn draw_secret_or_plain(
        &self,
        list: &mut DrawList,
        theme: &Theme,
        x: f32,
        y: f32,
        px: f32,
    ) {
        if self.secret {
            self.draw_secret(list, theme, x, y, px, theme.text);
        } else {
            text::draw(
                list,
                &self.text,
                x,
                y,
                px,
                theme.text,
                theme.font,
                text::Weight::Regular,
            );
            if self.focused {
                let shown: String = self.text.chars().take(self.cursor).collect();
                let w = text::width(&shown, px, theme.font, text::Weight::Regular);
                self.draw_caret(list, theme, x + w, y, px);
            }
        }
    }

    fn draw_secret(
        &self,
        list: &mut DrawList,
        theme: &Theme,
        x: f32,
        y: f32,
        px: f32,
        color: raven_core::color::Color,
    ) {
        let bullets = "•".repeat(self.text.chars().count());
        text::draw(list, &bullets, x, y, px, color, theme.font, text::Weight::Regular);
        if self.focused {
            let before = "•".repeat(self.cursor);
            let w = text::width(&before, px, theme.font, text::Weight::Regular);
            self.draw_caret(list, theme, x + w, y, px);
        }
    }

    fn draw_caret(
        &self,
        list: &mut DrawList,
        theme: &Theme,
        x: f32,
        y: f32,
        px: f32,
    ) {
        list.fill_rect(
            Rect::new(x + 1.0, y + 1.0, 1.5, px),
            theme.focus(),
            0.0,
        );
    }
}

/// The Braun input hairline — stronger than the card's own border so the
/// field reads as editable.
fn rams_field_border() -> raven_core::color::Color {
    raven_core::color::Color::parse("#8c8a83").unwrap()
}

fn char_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}
