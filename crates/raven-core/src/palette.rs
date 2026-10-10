//! Semantic color palette — theme colors resolved by role, not hardcoded.
//!
//! Widgets reference `ColorRole::Primary` etc.; the active `Palette` maps
//! roles to concrete colors. Palettes load from TOML files so users can
//! override any role without recompiling.

use crate::color::Color;

/// Semantic role for a palette color. Maps to a TOML token string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorRole {
    Primary,
    OnPrimary,
    Secondary,
    OnSecondary,
    Tertiary,
    OnTertiary,
    Error,
    OnError,
    Surface,
    OnSurface,
    SurfaceVariant,
    OnSurfaceVariant,
    Outline,
    Shadow,
    Hover,
    OnHover,
}

impl ColorRole {
    /// The TOML key for this role.
    pub const fn token(self) -> &'static str {
        match self {
            ColorRole::Primary => "primary",
            ColorRole::OnPrimary => "on_primary",
            ColorRole::Secondary => "secondary",
            ColorRole::OnSecondary => "on_secondary",
            ColorRole::Tertiary => "tertiary",
            ColorRole::OnTertiary => "on_tertiary",
            ColorRole::Error => "error",
            ColorRole::OnError => "on_error",
            ColorRole::Surface => "surface",
            ColorRole::OnSurface => "on_surface",
            ColorRole::SurfaceVariant => "surface_variant",
            ColorRole::OnSurfaceVariant => "on_surface_variant",
            ColorRole::Outline => "outline",
            ColorRole::Shadow => "shadow",
            ColorRole::Hover => "hover",
            ColorRole::OnHover => "on_hover",
        }
    }

    /// Parse a TOML token back into a role.
    pub fn from_token(s: &str) -> Option<Self> {
        match s {
            "primary" => Some(ColorRole::Primary),
            "on_primary" => Some(ColorRole::OnPrimary),
            "secondary" => Some(ColorRole::Secondary),
            "on_secondary" => Some(ColorRole::OnSecondary),
            "tertiary" => Some(ColorRole::Tertiary),
            "on_tertiary" => Some(ColorRole::OnTertiary),
            "error" => Some(ColorRole::Error),
            "on_error" => Some(ColorRole::OnError),
            "surface" => Some(ColorRole::Surface),
            "on_surface" => Some(ColorRole::OnSurface),
            "surface_variant" => Some(ColorRole::SurfaceVariant),
            "on_surface_variant" => Some(ColorRole::OnSurfaceVariant),
            "outline" => Some(ColorRole::Outline),
            "shadow" => Some(ColorRole::Shadow),
            "hover" => Some(ColorRole::Hover),
            "on_hover" => Some(ColorRole::OnHover),
            _ => None,
        }
    }

    /// All roles in a stable order (useful for iteration / TOML output).
    pub const ALL: [ColorRole; 16] = [
        ColorRole::Primary,
        ColorRole::OnPrimary,
        ColorRole::Secondary,
        ColorRole::OnSecondary,
        ColorRole::Tertiary,
        ColorRole::OnTertiary,
        ColorRole::Error,
        ColorRole::OnError,
        ColorRole::Surface,
        ColorRole::OnSurface,
        ColorRole::SurfaceVariant,
        ColorRole::OnSurfaceVariant,
        ColorRole::Outline,
        ColorRole::Shadow,
        ColorRole::Hover,
        ColorRole::OnHover,
    ];
}

/// A concrete set of colors for every role. Loaded from TOML or built in code.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Palette {
    pub primary: Color,
    pub on_primary: Color,
    pub secondary: Color,
    pub on_secondary: Color,
    pub tertiary: Color,
    pub on_tertiary: Color,
    pub error: Color,
    pub on_error: Color,
    pub surface: Color,
    pub on_surface: Color,
    pub surface_variant: Color,
    pub on_surface_variant: Color,
    pub outline: Color,
    pub shadow: Color,
    pub hover: Color,
    pub on_hover: Color,
}

impl Palette {
    /// Resolve a role to a concrete color.
    pub fn role(&self, role: ColorRole) -> Color {
        match role {
            ColorRole::Primary => self.primary,
            ColorRole::OnPrimary => self.on_primary,
            ColorRole::Secondary => self.secondary,
            ColorRole::OnSecondary => self.on_secondary,
            ColorRole::Tertiary => self.tertiary,
            ColorRole::OnTertiary => self.on_tertiary,
            ColorRole::Error => self.error,
            ColorRole::OnError => self.on_error,
            ColorRole::Surface => self.surface,
            ColorRole::OnSurface => self.on_surface,
            ColorRole::SurfaceVariant => self.surface_variant,
            ColorRole::OnSurfaceVariant => self.on_surface_variant,
            ColorRole::Outline => self.outline,
            ColorRole::Shadow => self.shadow,
            ColorRole::Hover => self.hover,
            ColorRole::OnHover => self.on_hover,
        }
    }

    /// Override a single role from a hex string. Unknown roles are ignored.
    pub fn set_hex(&mut self, token: &str, hex: &str) -> bool {
        let Some(role) = ColorRole::from_token(token) else {
            return false;
        };
        let Some(color) = Color::parse(hex) else {
            return false;
        };
        match role {
            ColorRole::Primary => self.primary = color,
            ColorRole::OnPrimary => self.on_primary = color,
            ColorRole::Secondary => self.secondary = color,
            ColorRole::OnSecondary => self.on_secondary = color,
            ColorRole::Tertiary => self.tertiary = color,
            ColorRole::OnTertiary => self.on_tertiary = color,
            ColorRole::Error => self.error = color,
            ColorRole::OnError => self.on_error = color,
            ColorRole::Surface => self.surface = color,
            ColorRole::OnSurface => self.on_surface = color,
            ColorRole::SurfaceVariant => self.surface_variant = color,
            ColorRole::OnSurfaceVariant => self.on_surface_variant = color,
            ColorRole::Outline => self.outline = color,
            ColorRole::Shadow => self.shadow = color,
            ColorRole::Hover => self.hover = color,
            ColorRole::OnHover => self.on_hover = color,
        }
        true
    }

    /// True when the surface is light (for auto text contrast).
    pub fn is_light(&self) -> bool {
        let luma = 0.2126 * self.surface.r + 0.7152 * self.surface.g + 0.0722 * self.surface.b;
        luma > 0.179
    }
}

/// A color that's either a role reference (resolved at paint time) or a
/// fixed color. Lets widgets say "use the outline color" without knowing
/// which concrete color that is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ColorSpec {
    Role(ColorRole),
    Fixed(Color),
}

impl ColorSpec {
    pub const fn role(role: ColorRole) -> Self {
        Self::Role(role)
    }

    pub const fn fixed(color: Color) -> Self {
        Self::Fixed(color)
    }

    /// Resolve against a palette.
    pub fn resolve(self, palette: &Palette) -> Color {
        match self {
            ColorSpec::Role(r) => palette.role(r),
            ColorSpec::Fixed(c) => c,
        }
    }

    /// Resolve and scale alpha.
    pub fn resolve_alpha(self, palette: &Palette, alpha: f32) -> Color {
        let mut c = self.resolve(palette);
        c.a *= alpha.clamp(0.0, 1.0);
        c
    }
}

impl From<Color> for ColorSpec {
    fn from(c: Color) -> Self {
        Self::Fixed(c)
    }
}

impl From<ColorRole> for ColorSpec {
    fn from(r: ColorRole) -> Self {
        Self::Role(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_palette() -> Palette {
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

    #[test]
    fn role_resolves_from_palette() {
        let p = test_palette();
        assert_eq!(p.role(ColorRole::Primary), Color::from_hex(0x6750a4));
        assert_eq!(p.role(ColorRole::Surface), Color::from_hex(0xfef7ff));
    }

    #[test]
    fn set_hex_overrides_role() {
        let mut p = test_palette();
        assert!(p.set_hex("primary", "#ff0000"));
        assert_eq!(p.primary, Color::from_hex(0xff0000));
        assert!(!p.set_hex("bogus", "#ff0000"));
        assert!(!p.set_hex("primary", "not-a-color"));
    }

    #[test]
    fn color_spec_resolves() {
        let p = test_palette();
        assert_eq!(ColorSpec::role(ColorRole::Primary).resolve(&p), Color::from_hex(0x6750a4));
        assert_eq!(ColorSpec::fixed(Color::RED).resolve(&p), Color::RED);
        let scaled = ColorSpec::role(ColorRole::Primary).resolve_alpha(&p, 0.5);
        assert_eq!(scaled.a, 0.5);
    }

    #[test]
    fn token_roundtrip() {
        for role in ColorRole::ALL {
            assert_eq!(ColorRole::from_token(role.token()), Some(role));
        }
        assert_eq!(ColorRole::from_token("bogus"), None);
    }

    #[test]
    fn light_detection() {
        let mut p = test_palette();
        assert!(p.is_light());
        p.surface = Color::from_hex(0x000000);
        assert!(!p.is_light());
    }
}
