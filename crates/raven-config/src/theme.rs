//! Theme overrides from `[theme]` in `config.toml`: any subset of the
//! raven-ui theme tokens, colors as `#rrggbb`/`#rrggbbaa` hex strings.

use raven_core::color::Color;
use serde::{Deserialize, Deserializer};

/// Partial theme: every key optional, absent keys keep the dark default.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThemePatch {
    #[serde(deserialize_with = "color_opt")]
    pub background: Option<Color>,
    #[serde(deserialize_with = "color_opt")]
    pub surface: Option<Color>,
    #[serde(deserialize_with = "color_opt")]
    pub surface_hover: Option<Color>,
    #[serde(deserialize_with = "color_opt")]
    pub surface_active: Option<Color>,
    #[serde(deserialize_with = "color_opt")]
    pub accent: Option<Color>,
    #[serde(deserialize_with = "color_opt")]
    pub text: Option<Color>,
    #[serde(deserialize_with = "color_opt")]
    pub text_dim: Option<Color>,
    #[serde(deserialize_with = "color_opt")]
    pub border: Option<Color>,
    #[serde(deserialize_with = "color_opt")]
    pub shadow_color: Option<Color>,
    pub radius: Option<f32>,
    pub radius_small: Option<f32>,
    pub gap: Option<f32>,
    pub padding: Option<f32>,
    pub shadow_blur: Option<f32>,
    pub shadow_lift: Option<f32>,
    pub font_size: Option<f32>,
    pub font_size_small: Option<f32>,
}

fn color_opt<'de, D>(d: D) -> Result<Option<Color>, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de::Error;
    let raw = String::deserialize(d)?;
    Color::parse(&raw)
        .map(Some)
        .ok_or_else(|| D::Error::custom(format!("invalid color {raw:?}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(toml: &str) -> Result<ThemePatch, toml::de::Error> {
        toml::from_str(toml)
    }

    #[test]
    fn empty_section_is_all_none() {
        let p = patch("").unwrap();
        assert!(p.accent.is_none());
        assert!(p.font_size.is_none());
    }

    #[test]
    fn partial_theme_parses() {
        let p = patch(
            r##"
            accent = "#ff0000"
            font_size = 17.5
            "##,
        )
        .unwrap();
        let accent = p.accent.unwrap();
        assert_eq!(accent.to_rgba8(), [255, 0, 0, 255]);
        assert_eq!(p.font_size, Some(17.5));
        assert!(p.background.is_none());
    }

    #[test]
    fn short_hex_with_alpha_parses() {
        let p = patch(r##"border = "#ffffff14""##).unwrap();
        let border = p.border.unwrap();
        let rgba = border.to_rgba8();
        assert_eq!(&rgba[0..3], &[255, 255, 255]);
        assert_eq!(rgba[3], 20);
    }

    #[test]
    fn bad_color_names_the_key_value() {
        let err = patch(r##"accent = "tomato""##).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("invalid color"), "got: {msg}");
        assert!(msg.contains("tomato"), "got: {msg}");
    }

    #[test]
    fn unknown_key_rejected() {
        let err = patch(r##"acent = "#ff0000""##).unwrap_err();
        assert!(err.to_string().contains("acent"), "got: {err}");
    }

    #[test]
    fn wrong_type_rejected() {
        assert!(patch(r##"font_size = "big""##).is_err());
    }
}
