//! sRGB color: hex parsing, alpha ops, lerp, and linear conversion for the GPU.

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const TRANSPARENT: Self = Self::new(0.0, 0.0, 0.0, 0.0);
    pub const BLACK: Self = Self::new(0.0, 0.0, 0.0, 1.0);
    pub const WHITE: Self = Self::new(1.0, 1.0, 1.0, 1.0);
    pub const RED: Self = Self::new(1.0, 0.0, 0.0, 1.0);

    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self::new(r, g, b, 1.0)
    }

    /// `0xRRGGBB` shorthand for inline color constants.
    pub const fn from_hex(hex: u32) -> Self {
        Self::rgb(
            ((hex >> 16) & 0xff) as f32 / 255.0,
            ((hex >> 8) & 0xff) as f32 / 255.0,
            (hex & 0xff) as f32 / 255.0,
        )
    }

    pub fn from_rgba8(rgba: [u8; 4]) -> Self {
        Self::new(
            rgba[0] as f32 / 255.0,
            rgba[1] as f32 / 255.0,
            rgba[2] as f32 / 255.0,
            rgba[3] as f32 / 255.0,
        )
    }

    pub fn to_rgba8(self) -> [u8; 4] {
        [
            (self.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.b.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ]
    }

    /// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa` (leading `#` optional).
    pub fn parse(s: &str) -> Option<Self> {
        let hex = s.strip_prefix('#').unwrap_or(s);
        if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let nibble = |i: usize| {
            char::from(hex.as_bytes()[i]).to_digit(16).unwrap() as f32 / 15.0
        };
        let byte = |i: usize| {
            let v = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
            Some(v as f32 / 255.0)
        };
        match hex.len() {
            3 => Some(Self::rgb(nibble(0), nibble(1), nibble(2))),
            4 => Some(Self::new(nibble(0), nibble(1), nibble(2), nibble(3))),
            6 => Some(Self::rgb(byte(0)?, byte(1)?, byte(2)?)),
            8 => Some(Self::new(byte(0)?, byte(1)?, byte(2)?, byte(3)?)),
            _ => None,
        }
    }

    pub fn with_alpha(mut self, a: f32) -> Self {
        self.a = a;
        self
    }

    pub fn lerp(a: Self, b: Self, t: f32) -> Self {
        Self {
            r: a.r + (b.r - a.r) * t,
            g: a.g + (b.g - a.g) * t,
            b: a.b + (b.b - a.b) * t,
            a: a.a + (b.a - a.a) * t,
        }
    }

    /// sRGB components → linear-light `[r, g, b, a]` for shaders and wgpu.
    pub fn to_linear(self) -> [f32; 4] {
        [
            srgb_to_linear(self.r),
            srgb_to_linear(self.g),
            srgb_to_linear(self.b),
            self.a,
        ]
    }

    pub fn from_linear(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self::new(
            linear_to_srgb(r),
            linear_to_srgb(g),
            linear_to_srgb(b),
            a,
        )
    }
}

impl Default for Color {
    fn default() -> Self {
        Self::TRANSPARENT
    }
}

impl From<Color> for [f32; 4] {
    fn from(c: Color) -> Self {
        [c.r, c.g, c.b, c.a]
    }
}

impl TryFrom<&str> for Color {
    type Error = ();

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        Color::parse(s).ok_or(())
    }
}

pub fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_forms() {
        assert_eq!(Color::parse("#fff"), Some(Color::WHITE));
        assert_eq!(Color::parse("#000000"), Some(Color::BLACK));
        assert_eq!(
            Color::parse("ff000080"),
            Some(Color::new(1.0, 0.0, 0.0, 128.0 / 255.0))
        );
        assert_eq!(Color::parse("#12345"), None);
        assert_eq!(Color::parse("nope"), None);
    }

    #[test]
    fn round_trips_rgba8() {
        let c = Color::from_rgba8([12, 34, 56, 255]);
        assert_eq!(c.to_rgba8(), [12, 34, 56, 255]);
    }

    #[test]
    fn linear_round_trip() {
        for &v in &[0.0f32, 0.05, 0.5, 1.0] {
            let back = linear_to_srgb(srgb_to_linear(v));
            assert!((back - v).abs() < 1e-4, "{v} -> {back}");
        }
    }

    #[test]
    fn lerp_and_alpha() {
        let m = Color::lerp(Color::BLACK, Color::WHITE, 0.5);
        assert!((m.r - 0.5).abs() < 1e-6);
        assert_eq!(Color::RED.with_alpha(0.3).a, 0.3);
    }
}
