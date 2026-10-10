//! Colors, spacing, radii and widget style tokens: Material as the
//! default plus named presets selected with `style = "..."` in
//! config.toml. Any `[theme]` overrides still apply on top of whichever
//! preset is chosen.
//!
//! Architecture (after noctalia):
//! - `Style` enum = which FORM the UI takes (layout, caps, structure)
//! - `Palette` (raven-core) = semantic color roles, loaded from TOML
//! - `Theme` = resolved colors + geometry for one frame's paint

use std::borrow::Cow;

use raven_core::color::Color;
use raven_core::palette::{ColorRole, Palette};
use raven_gfx::Shadow;

use raven_config::PaletteFile;

/// Named look presets for the shell. Material is the default preset —
/// the `style` key exists to opt into one of the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// Material You (M3): lavender tonal surfaces, purple primary,
    /// extra-soft 20px corners — the pastel Google look. The default.
    Material,
    /// Nothing OS: pure black, white text, red accent, sharp corners,
    /// caps lock everywhere.
    Nothing,
    /// One UI: light pastels, big radii, larger type.
    OneUi,
    /// macOS Tahoe: light glass, hairline borders, the system blue
    /// accent, translucent cards.
    MacOs,
    /// Dieter Rams / Braun: warm paper greys, near-square corners,
    /// an orange signal dot, spec-sheet typography.
    Rams,
}

impl Style {
    /// Accepted `style` values (aliases included); `None` = unknown.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "default" | "dark" | "material" | "material-you" | "materialyou" => {
                Some(Self::Material)
            }
            "nothing" => Some(Self::Nothing),
            "oneui" | "one-ui" | "samsung" => Some(Self::OneUi),
            "macos" | "mac" | "mac-os" | "osx" | "apple" => Some(Self::MacOs),
            "rams" | "dieter-rams" | "dieter_rams" | "dieter" | "braun" => Some(Self::Rams),
            _ => None,
        }
    }

    /// The canonical name used to find palette TOML files.
    pub const fn palette_name(self) -> &'static str {
        match self {
            Style::Material => "material",
            Style::Nothing => "nothing",
            Style::OneUi => "oneui",
            Style::MacOs => "macos",
            Style::Rams => "rams",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Theme {
    /// Which preset these tokens came from — widgets that vary their
    /// layout (the media card) match on this instead of inventing color
    /// heuristics.
    pub style: Style,
    /// The full semantic palette (roles → colors). Widgets that want
    /// role-based access use this; the flat fields below are the
    /// resolved common roles for quick access.
    pub palette: Palette,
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
    /// Type family for this preset — a name resolved against
    /// `assets/fonts/{family}-{weight}.ttf`; empty = the system default.
    pub font: &'static str,
    /// Optional display face for headlines (e.g. Nothing's dot-matrix
    /// Doto); empty = same as [`Self::font`].
    pub font_display: &'static str,
}

impl Theme {
    /// Build a Theme from a style enum + a loaded palette file.
    /// The palette file's colors and form tokens override the built-in
    /// preset defaults; the style enum controls form/structure behavior.
    pub fn from_palette(style: Style, pf: &PaletteFile) -> Self {
        // Start from the built-in preset, then overlay palette + form.
        let mut t = match style {
            Style::Material => Self::material(),
            Style::Nothing => Self::nothing(),
            Style::OneUi => Self::oneui(),
            Style::MacOs => Self::macos(),
            Style::Rams => Self::rams(),
        };
        t.style = style;
        t.palette = pf.palette.clone();

        // Map palette roles onto the flat fields.
        t.background = pf.palette.role(ColorRole::Surface);
        t.surface = pf.palette.role(ColorRole::SurfaceVariant);
        t.surface_hover = pf.palette.role(ColorRole::Hover);
        t.surface_active = pf.palette.role(ColorRole::SurfaceVariant);
        t.accent = pf.palette.role(ColorRole::Primary);
        t.text = pf.palette.role(ColorRole::OnSurface);
        t.text_dim = pf.palette.role(ColorRole::OnSurfaceVariant);
        t.border = pf.palette.role(ColorRole::Outline);
        t.shadow_color = pf.palette.role(ColorRole::Shadow);

        // Overlay form tokens from the [style] section.
        let f = &pf.form;
        if let Some(v) = f.radius { t.radius = v; }
        if let Some(v) = f.radius_small { t.radius_small = v; }
        if let Some(v) = f.gap { t.gap = v; }
        if let Some(v) = f.padding { t.padding = v; }
        if let Some(v) = f.shadow_blur { t.shadow_blur = v; }
        if let Some(v) = f.shadow_lift { t.shadow_lift = v; }
        if let Some(v) = f.font_size { t.font_size = v; }
        if let Some(v) = f.font_size_small { t.font_size_small = v; }
        // Fonts need 'static lifetime; leak the string (lives for the process).
        if let Some(ref s) = f.font {
            if !s.is_empty() {
                t.font = Box::leak(s.clone().into_boxed_str());
            }
        }
        if let Some(ref s) = f.font_display {
            if !s.is_empty() {
                t.font_display = Box::leak(s.clone().into_boxed_str());
            }
        }
        t
    }

    /// Resolve a palette role against this theme's palette.
    pub fn role(&self, role: ColorRole) -> Color {
        self.palette.role(role)
    }

    /// Material You light — M3 baseline purple scheme: pastel tonal
    /// surfaces, #6750a4 primary, extra-soft 20px corners.
    pub fn material() -> Self {
        Self {
            style: Style::Material,
            palette: default_material_palette(),
            background: Color::parse("#fef7ff").unwrap(),
            surface: Color::parse("#f3edf7").unwrap(),
            surface_hover: Color::parse("#ece6f0").unwrap(),
            surface_active: Color::parse("#e6e0e9").unwrap(),
            accent: Color::parse("#6750a4").unwrap(),
            text: Color::parse("#1d1b20").unwrap(),
            text_dim: Color::parse("#49454f").unwrap(),
            border: Color::parse("#1d1b2029").unwrap(),
            shadow_color: Color::new(56.0 / 255.0, 30.0 / 255.0, 114.0 / 255.0, 0.30),
            radius: 20.0,
            radius_small: 14.0,
            gap: 12.0,
            padding: 16.0,
            shadow_blur: 32.0,
            shadow_lift: 8.0,
            font_size: 15.0,
            font_size_small: 12.0,
            font: "figtree",
            font_display: "",
        }
    }

    /// Nothing OS — pitch black, white text, a single red accent and
    /// near-square corners; the card renders its chrome in caps. Flat by
    /// design: no drop shadows anywhere (blur/lift are zeroed).
    pub fn nothing() -> Self {
        Self {
            style: Style::Nothing,
            palette: default_material_palette(),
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
            shadow_blur: 0.0,
            shadow_lift: 0.0,
            font_size: 15.0,
            font_size_small: 12.0,
            font: "spacemono",
            font_display: "doto",
        }
    }

    /// One UI — light pastel canvas, Samsung-blue accent, very generous
    /// corner radii and a slightly larger type scale.
    pub fn oneui() -> Self {
        Self {
            style: Style::OneUi,
            palette: default_material_palette(),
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
            font: "",
            font_display: "",
        }
    }

    /// macOS Tahoe — light glass over the desktop (vibrancy), hairline
    /// white borders, the system blue accent, a big soft ambient shadow.
    pub fn macos() -> Self {
        Self {
            style: Style::MacOs,
            palette: default_material_palette(),
            background: Color::parse("#f5f5f79e").unwrap(),
            surface: Color::parse("#ffffffb3").unwrap(),
            surface_hover: Color::parse("#ffffffd9").unwrap(),
            surface_active: Color::parse("#ffffffee").unwrap(),
            accent: Color::parse("#0066d6").unwrap(),
            text: Color::parse("#1d1d1f").unwrap(),
            text_dim: Color::parse("#55555b").unwrap(),
            border: Color::parse("#ffffffb3").unwrap(),
            shadow_color: Color::new(0.0, 0.0, 0.0, 0.35),
            radius: 34.0,
            radius_small: 12.0,
            gap: 14.0,
            padding: 20.0,
            shadow_blur: 60.0,
            shadow_lift: 24.0,
            font_size: 15.0,
            font_size_small: 13.0,
            font: "inter",
            font_display: "",
        }
    }

    /// Dieter Rams / Braun — warm paper greys, near-square 4px corners,
    /// one orange signal dot, spec-sheet rows in a quiet grotesk.
    pub fn rams() -> Self {
        Self {
            style: Style::Rams,
            palette: default_material_palette(),
            background: Color::parse("#eceae3").unwrap(),
            surface: Color::parse("#f7f5f0").unwrap(),
            surface_hover: Color::parse("#f0eee6").unwrap(),
            surface_active: Color::parse("#e4e1d6").unwrap(),
            accent: Color::parse("#e8590c").unwrap(),
            text: Color::parse("#1f1f1d").unwrap(),
            text_dim: Color::parse("#55534e").unwrap(),
            border: Color::parse("#bdbab0").unwrap(),
            shadow_color: Color::new(0.0, 0.0, 0.0, 0.18),
            radius: 4.0,
            radius_small: 2.0,
            gap: 20.0,
            padding: 24.0,
            shadow_blur: 24.0,
            shadow_lift: 10.0,
            font_size: 15.0,
            font_size_small: 12.0,
            font: "hanken",
            font_display: "",
        }
    }

    pub fn shadow(&self) -> Shadow {
        Shadow {
            offset: [0.0, self.shadow_lift],
            blur: self.shadow_blur,
            color: self.shadow_color,
        }
    }

    /// The preset's shadow, or `None` when the style is flat (Nothing
    /// draws no shadows at all) — widgets pass this straight to `panel`.
    pub fn shadow_opt(&self) -> Option<Shadow> {
        if self.shadow_blur > 0.0 || self.shadow_lift > 0.0 {
            Some(self.shadow())
        } else {
            None
        }
    }

    /// Chrome text for the style: Nothing renders its UI in caps; the
    /// other presets keep the string as written.
    pub fn caps<'a>(&self, s: &'a str) -> Cow<'a, str> {
        if self.style == Style::Nothing {
            Cow::Owned(s.to_uppercase())
        } else {
            Cow::Borrowed(s)
        }
    }

    /// Where a focused/active widget points: the accent — or Nothing's
    /// white inversion, since its red is a signal color, never chrome.
    pub fn focus(&self) -> Color {
        if self.style == Style::Nothing {
            self.text
        } else {
            self.accent
        }
    }

    /// The 50%-strength version, for focus borders.
    pub fn focus_soft(&self) -> Color {
        if self.style == Style::Nothing {
            self.text.with_alpha(0.6)
        } else {
            self.accent.with_alpha(0.5)
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::material()
    }
}

/// A Material-ish default palette used when no TOML file is found.
fn default_material_palette() -> Palette {
    Palette {
        primary: Color::parse("#6750a4").unwrap(),
        on_primary: Color::WHITE,
        secondary: Color::parse("#625b71").unwrap(),
        on_secondary: Color::WHITE,
        tertiary: Color::parse("#7d5260").unwrap(),
        on_tertiary: Color::WHITE,
        error: Color::parse("#b3261e").unwrap(),
        on_error: Color::WHITE,
        surface: Color::parse("#fef7ff").unwrap(),
        on_surface: Color::parse("#1d1b20").unwrap(),
        surface_variant: Color::parse("#f3edf7").unwrap(),
        on_surface_variant: Color::parse("#49454f").unwrap(),
        outline: Color::parse("#79747e").unwrap(),
        shadow: Color::new(0.0, 0.0, 0.0, 0.3),
        hover: Color::parse("#ece6f0").unwrap(),
        on_hover: Color::parse("#1d1b20").unwrap(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_declare_their_style() {
        assert_eq!(Theme::default().style, Style::Material);
        assert_eq!(Theme::material().style, Style::Material);
        assert_eq!(Theme::nothing().style, Style::Nothing);
        assert_eq!(Theme::oneui().style, Style::OneUi);
        assert_eq!(Theme::macos().style, Style::MacOs);
        assert_eq!(Theme::rams().style, Style::Rams);
    }

    #[test]
    fn style_names_and_aliases_parse() {
        assert_eq!(Style::parse("default"), Some(Style::Material));
        assert_eq!(Style::parse("dark"), Some(Style::Material));
        assert_eq!(Style::parse("material"), Some(Style::Material));
        assert_eq!(Style::parse("material-you"), Some(Style::Material));
        assert_eq!(Style::parse("nothing"), Some(Style::Nothing));
        assert_eq!(Style::parse("one-ui"), Some(Style::OneUi));
        assert_eq!(Style::parse("samsung"), Some(Style::OneUi));
        assert_eq!(Style::parse("macos"), Some(Style::MacOs));
        assert_eq!(Style::parse("mac"), Some(Style::MacOs));
        assert_eq!(Style::parse("osx"), Some(Style::MacOs));
        assert_eq!(Style::parse("rams"), Some(Style::Rams));
        assert_eq!(Style::parse("dieter-rams"), Some(Style::Rams));
        assert_eq!(Style::parse("dieter"), Some(Style::Rams));
        assert_eq!(Style::parse("fancy"), None);
    }

    #[test]
    fn nothing_is_black_with_red_accent() {
        let t = Theme::nothing();
        assert_eq!(t.background.to_rgba8(), [0, 0, 0, 255]);
        assert_eq!(t.accent.to_rgba8(), [255, 0, 0, 255]);
        assert!(t.radius <= 4.0, "Nothing is square-ish");
        // flat: widgets must not draw shadows under this style
        assert!(t.shadow_opt().is_none(), "Nothing draws no shadows");
        // its red is a signal, never chrome: focus inverts to white
        assert_eq!(t.focus().to_rgba8(), [255, 255, 255, 255]);
        // and its chrome text is caps
        assert_eq!(t.caps("Password"), "PASSWORD");
        // Space Mono body, Doto dot-matrix headlines
        assert_eq!(t.font, "spacemono");
        assert_eq!(t.font_display, "doto");
    }

    #[test]
    fn macos_is_translucent_light_glass() {
        let t = Theme::macos();
        // vibrancy: the card background carries alpha over the desktop
        assert!(t.background.to_rgba8()[3] < 255, "translucent card");
        // Tahoe system blue
        assert_eq!(t.accent.to_rgba8(), [0, 102, 214, 255], "system blue");
        // big soft glass card corners
        assert!(t.radius >= 28.0, "Tahoe cards are 30px+");
        // the ambient shadow is wide and deep
        assert!(t.shadow_blur >= 40.0);
        // caps stay off, focus is the blue accent
        assert_eq!(t.caps("Password"), "Password");
        assert_eq!(t.focus().to_rgba8(), [0, 102, 214, 255]);
        assert_eq!(t.font, "inter");
    }

    #[test]
    fn rams_is_warm_paper_with_orange_signal() {
        let t = Theme::rams();
        // warm off-white card, near-black ink
        let [r, _g, b, _] = t.background.to_rgba8();
        assert!(r > 220 && b < r, "warm paper");
        assert_eq!(t.accent.to_rgba8(), [0xe8, 0x59, 0x0c, 0xff], "Braun orange");
        assert!(t.radius <= 6.0, "Rams is square-ish");
        assert_eq!(t.font, "hanken");
        assert_eq!(t.caps("Password"), "Password");
    }

    #[test]
    fn styled_presets_expose_a_shadow_or_none() {
        assert!(Theme::material().shadow_opt().is_some());
        assert!(Theme::macos().shadow_opt().is_some());
        assert!(Theme::oneui().shadow_opt().is_some());
        assert!(Theme::rams().shadow_opt().is_some());
        assert!(Theme::nothing().shadow_opt().is_none());
    }

    #[test]
    fn material_is_light_with_lavender_primary() {
        let t = Theme::material();
        let [r, g, b, _] = t.background.to_rgba8();
        assert!(
            u16::from(r) + u16::from(g) + u16::from(b) > 600,
            "M3 light tonal surface"
        );
        assert_eq!(t.accent.to_rgba8(), [0x67, 0x50, 0xa4, 0xff], "primary");
        assert!(t.radius >= 18.0, "M3 extra-large corners");
        // card surface must read as tinted, never black
        let [r, g, b, _] = t.surface.to_rgba8();
        assert!(u16::from(r) + u16::from(g) + u16::from(b) > 550, "tonal");
    }

    #[test]
    fn oneui_is_light_with_big_radii() {
        let t = Theme::oneui();
        let [r, g, b, _] = t.background.to_rgba8();
        assert!(u16::from(r) + u16::from(g) + u16::from(b) > 300, "light bg");
        assert!(t.radius >= 28.0, "One UI loves big corners");
        assert!(t.font_size > Theme::material().font_size, "bigger type");
    }

    #[test]
    fn from_palette_overrides_flat_fields() {
        use raven_core::palette::ColorRole;
        let pf = raven_config::parse_palette(
            r##"
            [palette]
            primary = "#ff0000"
            surface = "#00ff00"
            on_surface = "#0000ff"
            outline = "#ffff00"

            [style]
            radius = 99.0
            font_size = 20.0
            "##,
            "test",
        )
        .unwrap();
        let t = Theme::from_palette(Style::Material, &pf);
        assert_eq!(t.accent, Color::from_hex(0xff0000));
        assert_eq!(t.background, Color::from_hex(0x00ff00));
        assert_eq!(t.text, Color::from_hex(0x0000ff));
        assert_eq!(t.border, Color::from_hex(0xffff00));
        assert_eq!(t.radius, 99.0);
        assert_eq!(t.font_size, 20.0);
        assert_eq!(t.role(ColorRole::Primary), Color::from_hex(0xff0000));
    }

    #[test]
    fn palette_style_name_matches_file() {
        assert_eq!(Style::Material.palette_name(), "material");
        assert_eq!(Style::Nothing.palette_name(), "nothing");
        assert_eq!(Style::OneUi.palette_name(), "oneui");
        assert_eq!(Style::MacOs.palette_name(), "macos");
        assert_eq!(Style::Rams.palette_name(), "rams");
    }
}
