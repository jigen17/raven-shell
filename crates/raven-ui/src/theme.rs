//! Colors, spacing, radii and widget style tokens: a dark default plus
//! named presets selected with `style = "..."` in config.toml. Any `[theme]`
//! overrides still apply on top of whichever preset is chosen.

use raven_core::color::Color;
use raven_gfx::Shadow;

/// Named look presets for the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// The original raven dark theme.
    Default,
    /// Material You (M3) dark: tonal surfaces, lavender primary, soft radii.
    Material,
    /// Nothing OS: pure black, white text, red accent, sharp corners,
    /// caps lock everywhere.
    Nothing,
    /// One UI: light pastels, big radii, larger type.
    OneUi,
}

impl Style {
    /// Accepted `style` values (aliases included); `None` = unknown.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "default" | "dark" => Some(Self::Default),
            "material" | "material-you" | "materialyou" => Some(Self::Material),
            "nothing" => Some(Self::Nothing),
            "oneui" | "one-ui" | "samsung" => Some(Self::OneUi),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Theme {
    /// Which preset these tokens came from — widgets that vary their
    /// layout (the media card) match on this instead of inventing color
    /// heuristics.
    pub style: Style,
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
            style: Style::Default,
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

    /// Material You dark — M3 tonal roles: neutral surfaces that tint
    /// toward the primary, lavender accent, medium-soft corners.
    pub fn material() -> Self {
        Self {
            style: Style::Material,
            background: Color::parse("#141218").unwrap(),
            surface: Color::parse("#211f26").unwrap(),
            surface_hover: Color::parse("#2b2930").unwrap(),
            surface_active: Color::parse("#36343b").unwrap(),
            accent: Color::parse("#d0bcff").unwrap(),
            text: Color::parse("#e6e0e9").unwrap(),
            text_dim: Color::parse("#938f99").unwrap(),
            border: Color::parse("#ffffff1f").unwrap(),
            shadow_color: Color::new(0.0, 0.0, 0.0, 0.5),
            radius: 20.0,
            radius_small: 14.0,
            gap: 12.0,
            padding: 16.0,
            shadow_blur: 32.0,
            shadow_lift: 12.0,
            font_size: 15.0,
            font_size_small: 12.0,
        }
    }

    /// Nothing OS — pitch black, white text, a single red accent and
    /// near-square corners; the card renders its chrome in caps.
    pub fn nothing() -> Self {
        Self {
            style: Style::Nothing,
            background: Color::parse("#000000").unwrap(),
            surface: Color::parse("#0f0f0f").unwrap(),
            surface_hover: Color::parse("#191919").unwrap(),
            surface_active: Color::parse("#262626").unwrap(),
            accent: Color::parse("#ff0000").unwrap(),
            text: Color::parse("#ffffff").unwrap(),
            text_dim: Color::parse("#8c8c8c").unwrap(),
            border: Color::parse("#ffffff26").unwrap(),
            shadow_color: Color::new(0.0, 0.0, 0.0, 0.6),
            radius: 4.0,
            radius_small: 2.0,
            gap: 10.0,
            padding: 16.0,
            shadow_blur: 24.0,
            shadow_lift: 8.0,
            font_size: 15.0,
            font_size_small: 12.0,
        }
    }

    /// One UI — light pastel canvas, Samsung-blue accent, very generous
    /// corner radii and a slightly larger type scale.
    pub fn oneui() -> Self {
        Self {
            style: Style::OneUi,
            background: Color::parse("#f4f6fa").unwrap(),
            surface: Color::parse("#ffffff").unwrap(),
            surface_hover: Color::parse("#e9eef6").unwrap(),
            surface_active: Color::parse("#dce4f0").unwrap(),
            accent: Color::parse("#2f7bf6").unwrap(),
            text: Color::parse("#16181d").unwrap(),
            text_dim: Color::parse("#6a7280").unwrap(),
            border: Color::parse("#00000014").unwrap(),
            shadow_color: Color::new(0.0, 0.0, 0.0, 0.18),
            radius: 32.0,
            radius_small: 20.0,
            gap: 12.0,
            padding: 18.0,
            shadow_blur: 36.0,
            shadow_lift: 14.0,
            font_size: 16.0,
            font_size_small: 13.0,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_declare_their_style() {
        assert_eq!(Theme::dark().style, Style::Default);
        assert_eq!(Theme::material().style, Style::Material);
        assert_eq!(Theme::nothing().style, Style::Nothing);
        assert_eq!(Theme::oneui().style, Style::OneUi);
    }

    #[test]
    fn style_names_and_aliases_parse() {
        assert_eq!(Style::parse("default"), Some(Style::Default));
        assert_eq!(Style::parse("dark"), Some(Style::Default));
        assert_eq!(Style::parse("material"), Some(Style::Material));
        assert_eq!(Style::parse("material-you"), Some(Style::Material));
        assert_eq!(Style::parse("nothing"), Some(Style::Nothing));
        assert_eq!(Style::parse("one-ui"), Some(Style::OneUi));
        assert_eq!(Style::parse("samsung"), Some(Style::OneUi));
        assert_eq!(Style::parse("fancy"), None);
    }

    #[test]
    fn nothing_is_black_with_red_accent() {
        let t = Theme::nothing();
        assert_eq!(t.background.to_rgba8(), [0, 0, 0, 255]);
        assert_eq!(t.accent.to_rgba8(), [255, 0, 0, 255]);
        assert!(t.radius <= 4.0, "Nothing is square-ish");
    }

    #[test]
    fn oneui_is_light_with_big_radii() {
        let t = Theme::oneui();
        let [r, g, b, _] = t.background.to_rgba8();
        assert!(u16::from(r) + u16::from(g) + u16::from(b) > 300, "light bg");
        assert!(t.radius >= 28.0, "One UI loves big corners");
        assert!(t.font_size > Theme::dark().font_size, "bigger type");
    }
}
