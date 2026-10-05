//! raven-decode — image decoding off the render path.
//!
//! Produces raw RGBA8 buffers for raven-gfx to upload as textures.
//! Heavy files can be decoded on a worker thread later (raven-core::task).

use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("couldn't open {path}: {source}")]
    Image {
        path: String,
        #[source]
        source: image::ImageError,
    },
}

/// A decoded image in RGBA8, ready for GPU upload.
#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl DecodedImage {
    pub fn aspect(&self) -> f32 {
        self.width as f32 / self.height as f32
    }
}

/// Decode an image file to RGBA8.
pub fn decode_path(path: impl AsRef<Path>) -> Result<DecodedImage, DecodeError> {
    let path = path.as_ref();
    let img = image::open(path)
        .map_err(|source| DecodeError::Image {
            path: path.display().to_string(),
            source,
        })?
        .to_rgba8();
    let (width, height) = img.dimensions();
    Ok(DecodedImage {
        rgba: img.into_raw(),
        width,
        height,
    })
}

/// Decode and downscale so the longest side fits in `max` px — for UI
/// thumbnails. Composited over black: transparent source pixels must show
/// as opaque black, not punch through whatever sits behind the thumb.
pub fn thumbnail_path(path: impl AsRef<Path>, max: u32) -> Result<DecodedImage, DecodeError> {
    let path = path.as_ref();
    let img = image::open(path).map_err(|source| DecodeError::Image {
        path: path.display().to_string(),
        source,
    })?;
    let thumb = img.thumbnail(max, max);
    let rgba = thumb.to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut raw = rgba.into_raw();
    flatten_over_black(&mut raw);
    Ok(DecodedImage {
        rgba: raw,
        width,
        height,
    })
}

fn flatten_over_black(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a < 255 {
            px[0] = (px[0] as u32 * a / 255) as u8;
            px[1] = (px[1] as u32 * a / 255) as u8;
            px[2] = (px[2] as u32 * a / 255) as u8;
            px[3] = 255;
        }
    }
}
