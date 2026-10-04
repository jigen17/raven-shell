//! Colors, spacing, radii and widget style tokens. One dark default for now.

use raven_core::color::Color;
use raven_gfx::Shadow;

#[derive(Clone, Debug)]
pub struct Theme {
    pub background: Color,
    pub surface: Color,
    pub surface_hover: Color,
    pub surface_active: Color,
    pub accent: Color,
    pub text: Color,
    pub text_dim: Color,
    pub border: Color,
    pub shadow_color: Color,
    pub radius: f32,
    pub radius_small: f32,
    pub gap: f32,
    pub padding: f32,
    pub shadow_blur: f32,
    pub shadow_lift: f32,
    pub font_size: f32,
    pub font_size_small: f32,
}

impl Theme {
    pub fn dark() -> Self {
        Self {
            background: Color::parse("#14161c").unwrap(),
            surface: Color::parse("#1e222c").unwrap(),
            surface_hover: Color::parse("#2a3040").unwrap(),
            surface_active: Color::parse("#38415a").unwrap(),
            accent: Color::parse("#7aa2f7").unwrap(),
            text: Color::parse("#c8cfdc").unwrap(),
            text_dim: Color::parse("#6b7385").unwrap(),
            border: Color::parse("#ffffff14").unwrap(),
            shadow_color: Color::new(0.0, 0.0, 0.0, 0.45),
            radius: 14.0,
            radius_small: 8.0,
            gap: 10.0,
            padding: 16.0,
            shadow_blur: 28.0,
            shadow_lift: 10.0,
            font_size: 15.0,
            font_size_small: 12.0,
        }
    }

    pub fn shadow(&self) -> Shadow {
        Shadow {
            offset: [0.0, self.shadow_lift],
            blur: self.shadow_blur,
            color: self.shadow_color,
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}
