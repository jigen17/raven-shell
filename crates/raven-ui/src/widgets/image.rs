//! Image drawing: fit math plus one textured quad.
//!
//! No store and no decode here — the caller owns the [`TextureId`]. The
//! [`ImageStore`](super::icon::ImageStore) is what turns a name or a path
//! into one of these.

use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_gfx::{DrawList, TextureId};

const FULL_UV: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// How the source's aspect ratio maps onto the destination box.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Fit {
    /// Fill the box, cropping the overflow — `background-size: cover`.
    #[default]
    Cover,
    /// Fit inside the box, letterboxing the remainder.
    Contain,
    /// Stretch to the box, ignoring the source aspect.
    Stretch,
}

/// A decoded, GPU-resident image drawn into a rect.
pub struct Image {
    tex: Option<(TextureId, f32)>,
    fit: Fit,
    tint: Color,
    shear: f32,
}

impl Default for Image {
    fn default() -> Self {
        Self::missing()
    }
}

impl Image {
    /// An image with pixels behind it.
    pub fn new(tex: TextureId, aspect: f32) -> Self {
        Self {
            tex: Some((tex, aspect)),
            fit: Fit::Cover,
            tint: Color::WHITE,
            shear: 0.0,
        }
    }

    /// An image whose texture never arrived: [`paint`] draws nothing, so a
    /// caller can put a fallback underneath without branching itself.
    pub fn missing() -> Self {
        Self {
            tex: None,
            fit: Fit::Cover,
            tint: Color::WHITE,
            shear: 0.0,
        }
    }

    pub fn fit(mut self, fit: Fit) -> Self {
        self.fit = fit;
        self
    }

    /// Modulate the quad — panel opacity, tinting, darkening.
    pub fn tint(mut self, tint: Color) -> Self {
        self.tint = tint;
        self
    }

    /// Skew horizontally when drawn, for sheared strips.
    pub fn shear(mut self, shear: f32) -> Self {
        self.shear = shear;
        self
    }

    pub fn is_ready(&self) -> bool {
        self.tex.is_some()
    }

    pub fn paint(&self, list: &mut DrawList, rect: Rect) {
        let Some((tex, aspect)) = self.tex else {
            return;
        };
        let (dst, uv) = match self.fit {
            Fit::Cover => (rect, cover_uv(aspect, rect.w, rect.h)),
            Fit::Contain => (contain(aspect, rect), FULL_UV),
            Fit::Stretch => (rect, FULL_UV),
        };
        if self.shear != 0.0 {
            list.quad_shear(tex, dst, uv, self.tint, self.shear);
        } else {
            list.quad(tex, dst, uv, self.tint);
        }
    }
}

/// UV window that fills the destination box by cropping the source
/// (center-crop, like `background-size: cover`).
pub fn cover_uv(aspect: f32, dw: f32, dh: f32) -> [f32; 4] {
    let da = dw / dh.max(1.0);
    if da > aspect {
        let dv = (1.0 - aspect / da) * 0.5;
        [0.0, dv, 1.0, 1.0 - dv]
    } else {
        let du = (1.0 - da / aspect) * 0.5;
        [du, 0.0, 1.0 - du, 1.0]
    }
}

/// Down-scale `aspect` into `r` preserving proportions (letterbox box).
pub fn contain(aspect: f32, r: Rect) -> Rect {
    let ra = r.w / r.h.max(1.0);
    if aspect > ra {
        let h = r.w / aspect.max(0.001);
        Rect::new(r.x, r.y + (r.h - h) * 0.5, r.w, h)
    } else {
        let w = r.h * aspect;
        Rect::new(r.x + (r.w - w) * 0.5, r.y, w, r.h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_crops_the_long_axis() {
        // Wide source into a square box: crop left/right, full v.
        let uv = cover_uv(2.0, 100.0, 100.0);
        assert_eq!(uv[0], 0.25);
        assert_eq!(uv[2], 0.75);
        assert_eq!(uv[1], 0.0);
        assert_eq!(uv[3], 1.0);

        // Tall source into a wide box: crop top/bottom, full u.
        let uv = cover_uv(0.5, 100.0, 100.0);
        assert_eq!(uv[0], 0.0);
        assert_eq!(uv[2], 1.0);
        assert_eq!(uv[1], 0.25);
        assert_eq!(uv[3], 0.75);
    }

    #[test]
    fn cover_of_matching_aspect_is_full() {
        assert_eq!(cover_uv(1.5, 150.0, 100.0), FULL_UV);
    }

    #[test]
    fn contain_letterboxes_inside() {
        // Wide source in a square box: shrinks to full width, centred.
        let r = contain(2.0, Rect::new(10.0, 10.0, 100.0, 100.0));
        assert_eq!((r.x, r.y, r.w, r.h), (10.0, 35.0, 100.0, 50.0));

        // Tall source in a wide box: shrinks to full height, centred.
        let r = contain(0.5, Rect::new(10.0, 10.0, 100.0, 100.0));
        assert_eq!((r.x, r.y, r.w, r.h), (35.0, 10.0, 50.0, 100.0));
    }
}
