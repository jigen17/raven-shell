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
/// thumbnails.
pub fn thumbnail_path(path: impl AsRef<Path>, max: u32) -> Result<DecodedImage, DecodeError> {
    let path = path.as_ref();
    let img = image::open(path).map_err(|source| DecodeError::Image {
        path: path.display().to_string(),
        source,
    })?;
    let thumb = img.thumbnail(max, max);
    let rgba = thumb.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(DecodedImage {
        rgba: rgba.into_raw(),
        width,
        height,
    })
}
