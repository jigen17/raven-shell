//! Palette + style-form loading from TOML files.
//!
//! Palette files live in `assets/palettes/{name}.toml` and contain a
//! `[palette]` section (16 semantic color roles) and a `[style]` section
//! (geometry tokens: radius, spacing, font sizes). Users can drop a
//! custom `.toml` in `~/.config/raven/palettes/` to override any role.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use raven_core::color::Color;
use raven_core::palette::{ColorRole, Palette};
use serde::Deserialize;

/// Geometry tokens — form, not color. Loaded from the `[style]` section.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StyleForm {
    pub radius: Option<f32>,
    pub radius_small: Option<f32>,
    pub gap: Option<f32>,
    pub padding: Option<f32>,
    pub shadow_blur: Option<f32>,
    pub shadow_lift: Option<f32>,
    pub font_size: Option<f32>,
    pub font_size_small: Option<f32>,
    pub font: Option<String>,
    pub font_display: Option<String>,
}

/// A loaded palette file: colors + form.
#[derive(Debug, Clone)]
pub struct PaletteFile {
    pub palette: Palette,
    pub form: StyleForm,
    /// Which roles were explicitly set (vs. left at default).
    pub overrides: Vec<ColorRole>,
}

impl Default for PaletteFile {
    fn default() -> Self {
        Self {
            palette: default_palette(),
            form: StyleForm::default(),
            overrides: Vec::new(),
        }
    }
}

/// Raw TOML structure for a palette file.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawPaletteFile {
    palette: HashMap<String, String>,
    style: StyleForm,
}

impl Default for RawPaletteFile {
    fn default() -> Self {
        Self {
            palette: HashMap::new(),
            style: StyleForm::default(),
        }
    }
}

/// Load a palette from a TOML file. Unknown color tokens are ignored
/// (so a user file can add future roles without breaking). Bad hex
/// values are skipped with a warning.
pub fn load_palette(path: &Path) -> Result<PaletteFile, PaletteError> {
    let content = std::fs::read_to_string(path).map_err(|source| PaletteError::Read {
        path: path.display().to_string(),
        source,
    })?;
    parse_palette(&content, &path.display().to_string())
}

/// Parse palette TOML from a string.
pub fn parse_palette(content: &str, source_name: &str) -> Result<PaletteFile, PaletteError> {
    let raw: RawPaletteFile = toml::from_str(content).map_err(|source| PaletteError::Parse {
        path: source_name.to_string(),
        source,
    })?;

    let mut palette = default_palette();
    let mut overrides = Vec::new();

    for (token, hex) in &raw.palette {
        if let Some(role) = ColorRole::from_token(token) {
            if Color::parse(hex).is_some() {
                palette.set_hex(token, hex);
                overrides.push(role);
            } else {
                log::warn!("palette {source_name}: bad color for '{token}': {hex}");
            }
        } else {
            log::debug!("palette {source_name}: unknown token '{token}'");
        }
    }

    Ok(PaletteFile {
        palette,
        form: raw.style,
        overrides,
    })
}

/// Find a palette by style name. Searches user dir first, then bundled assets.
pub fn find_palette(style_name: &str) -> Option<PathBuf> {
    // User override: ~/.config/raven/palettes/{name}.toml
    if let Some(user_dir) = dirs::config_dir() {
        let user_path = user_dir
            .join("raven")
            .join("palettes")
            .join(format!("{style_name}.toml"));
        if user_path.is_file() {
            return Some(user_path);
        }
    }
    // Bundled: assets/palettes/{name}.toml (search relative to cwd and binary)
    for base in ["assets", "../../assets", "../assets"] {
        let path = Path::new(base).join("palettes").join(format!("{style_name}.toml"));
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// Load a palette by style name; falls back to the built-in default palette.
pub fn load_palette_for_style(style_name: &str) -> PaletteFile {
    if let Some(path) = find_palette(style_name) {
        match load_palette(&path) {
            Ok(p) => return p,
            Err(e) => log::warn!("failed to load palette {style_name}: {e}"),
        }
    }
    PaletteFile::default()
}

/// A reasonable default palette (Material-ish) used when no TOML is found.
fn default_palette() -> Palette {
    Palette {
        primary: Color::from_hex(0x6750a4),
        on_primary: Color::WHITE,
        secondary: Color::from_hex(0x625b71),
        on_secondary: Color::WHITE,
        tertiary: Color::from_hex(0x7d5260),
        on_tertiary: Color::WHITE,
        error: Color::from_hex(0xb3261e),
        on_error: Color::WHITE,
        surface: Color::from_hex(0xfef7ff),
        on_surface: Color::from_hex(0x1d1b20),
        surface_variant: Color::from_hex(0xe7e0ec),
        on_surface_variant: Color::from_hex(0x49454f),
        outline: Color::from_hex(0x79747e),
        shadow: Color::new(0.0, 0.0, 0.0, 0.3),
        hover: Color::from_hex(0xe7e0ec),
        on_hover: Color::from_hex(0x1d1b20),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PaletteError {
    #[error("read {path}: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("parse {path}: {source}")]
    Parse {
        path: String,
        #[source]
        source: toml::de::Error,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_full_palette() {
        let toml = r##"
            [palette]
            primary = "#ff0000"
            on_surface = "#000000"
            outline = "#333333"

            [style]
            radius = 16.0
            font = "inter"
        "##;
        let pf = parse_palette(toml, "test").unwrap();
        assert_eq!(pf.palette.primary, Color::from_hex(0xff0000));
        assert_eq!(pf.palette.on_surface, Color::from_hex(0x000000));
        assert_eq!(pf.form.radius, Some(16.0));
        assert_eq!(pf.form.font.as_deref(), Some("inter"));
        assert_eq!(pf.overrides.len(), 3);
    }

    #[test]
    fn unknown_tokens_ignored() {
        let toml = r##"
            [palette]
            bogus_token = "#ff0000"
            primary = "#00ff00"
        "##;
        let pf = parse_palette(toml, "test").unwrap();
        assert_eq!(pf.palette.primary, Color::from_hex(0x00ff00));
        assert_eq!(pf.overrides.len(), 1);
    }

    #[test]
    fn bad_hex_skipped() {
        let toml = r##"
            [palette]
            primary = "not-a-color"
            surface = "#ffffff"
        "##;
        let pf = parse_palette(toml, "test").unwrap();
        assert_ne!(pf.palette.primary, Color::from_hex(0xffffff));
        assert_eq!(pf.palette.surface, Color::WHITE);
    }

    #[test]
    fn default_palette_when_no_file() {
        let pf = load_palette_for_style("nonexistent-style-xyz");
        assert!(pf.overrides.is_empty());
        assert_eq!(pf.palette.primary, Color::from_hex(0x6750a4));
    }
}
