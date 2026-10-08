//! CPU image prep for surfaces that must show a picture before their own
//! GPU pipeline exists — the session lock's blurred wallpaper backdrop is
//! built here from the wallpaper the shell already decoded.

use image::imageops::{self, FilterType};

use crate::DecodedImage;

/// Width the wallpaper copy kept for backdrops is scaled to. Small enough
/// to hold in RAM (~2 MB) and to blur quickly, large enough that the GPU's
/// upscale back to output size stays smooth under the blur.
pub const BACKDROP_W: u32 = 960;

fn buffer(img: &DecodedImage) -> image::RgbaImage {
    image::RgbaImage::from_raw(img.width, img.height, img.rgba.clone())
        .expect("decoded buffer matches its own dimensions")
}

/// Scale to `w` px wide, height following the aspect ratio. Never
/// upscales: a smaller source comes back untouched.
pub fn downscale(img: &DecodedImage, w: u32) -> DecodedImage {
    if img.width == 0 || img.height == 0 {
        return img.clone();
    }
    if img.width <= w {
        return img.clone();
    }
    let h = ((img.height as f64) * (w as f64) / (img.width as f64))
        .round()
        .max(1.0) as u32;
    let out = imageops::resize(&buffer(img), w, h, FilterType::Triangle);
    DecodedImage {
        rgba: out.into_raw(),
        width: w,
        height: h,
    }
}

/// Gaussian-blur (`sigma` in pixels) — the lockscreen backdrop-filter.
pub fn blur(img: &DecodedImage, sigma: f32) -> DecodedImage {
    if img.width == 0 || img.height == 0 {
        return img.clone();
    }
    let out = imageops::blur(&buffer(img), sigma);
    DecodedImage {
        rgba: out.into_raw(),
        width: img.width,
        height: img.height,
    }
}

/// The lockscreen's backdrop in one step: downscale, then blur. The
/// smaller working size is what keeps the blur cheap enough to run when
/// the session locks.
pub fn backdrop(img: &DecodedImage, sigma: f32) -> DecodedImage {
    blur(&downscale(img, BACKDROP_W), sigma)
}
