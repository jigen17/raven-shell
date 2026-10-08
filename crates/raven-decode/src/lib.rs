//! raven-decode — image decoding off the render path.
//!
//! Produces raw RGBA8 buffers for raven-gfx to upload as textures.
//! Heavy files can be decoded on a worker thread later (raven-core::task).
//!
//! Thumbnails follow the skwd idea of pre-baked previews: the first decode
//! downscales and stores a PNG under the cache dir (`raven/thumbs`), so
//! later opens read the small file instead of re-decoding the original.

use std::hash::{Hash, Hasher};
use std::path::Path;
use std::time::{Instant, UNIX_EPOCH};

pub mod ops;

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
    let img = open_any(path)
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
/// A miss decodes the original and stores the result in the thumbnail
/// cache; a hit skips the original entirely.
pub fn thumbnail_path(path: impl AsRef<Path>, max: u32) -> Result<DecodedImage, DecodeError> {
    let path = path.as_ref();
    if let Some(hit) = load_cached(path, max) {
        log::debug!("thumb cache hit {}", path.display());
        return Ok(hit);
    }
    let started = Instant::now();
    let img = open_any(path).map_err(|source| DecodeError::Image {
        path: path.display().to_string(),
        source,
    })?;
    let thumb = img.thumbnail(max, max);
    let rgba = thumb.to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut raw = rgba.into_raw();
    flatten_over_black(&mut raw);
    log::debug!(
        "thumb decode {} in {}ms",
        path.display(),
        started.elapsed().as_millis()
    );
    let out = DecodedImage {
        rgba: raw,
        width,
        height,
    };
    store_cached(path, max, &out);
    Ok(out)
}

/// Does the on-disk thumbnail cache already hold this file's thumb?
/// Startup uses it to skip warmups that would only re-read a cache hit.
pub fn is_cached(src: &Path, max: u32) -> bool {
    cache_file(src, max).is_some_and(|f| f.exists())
}

/// Cache location for a thumbnail: keyed by source path, target size,
/// file length and mtime, so edits and size changes produce a new entry.
fn cache_file(src: &Path, max: u32) -> Option<std::path::PathBuf> {
    let meta = std::fs::metadata(src).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    src.as_os_str().hash(&mut h);
    max.hash(&mut h);
    meta.len().hash(&mut h);
    mtime.hash(&mut h);
    let dir = dirs::cache_dir()?.join("raven").join("thumbs");
    Some(dir.join(format!("{:016x}.png", h.finish())))
}

fn load_cached(src: &Path, max: u32) -> Option<DecodedImage> {
    let file = cache_file(src, max)?;
    let img = open_any(&file).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(DecodedImage {
        rgba: img.into_raw(),
        width,
        height,
    })
}

fn store_cached(src: &Path, max: u32, img: &DecodedImage) {
    let Some(file) = cache_file(src, max) else {
        return;
    };
    let Some(dir) = file.parent() else {
        return;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("thumb");
    let tmp = dir.join(format!(".{stem}.{}.png", std::process::id()));
    let saved = image::save_buffer(
        &tmp,
        &img.rgba,
        img.width,
        img.height,
        image::ColorType::Rgba8,
    );
    if saved.is_err() {
        return;
    }
    let _ = std::fs::rename(&tmp, &file);
}

/// Open by content sniffing: `image::open` trusts the path suffix and
/// errors on unknown extensions — the art cache names files `.img`, and
/// players hand over extensionless temp paths, so guess from the bytes.
fn open_any(path: &Path) -> image::ImageResult<image::DynamicImage> {
    image::ImageReader::open(path)?.with_guessed_format()?.decode()
}

fn flatten_over_black(rgba: &mut [u8]) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3] as u32;
        if a < 255 {
            px[0] = (px[0] as u32 * a / 255) as u8;
            px[1] = (px[1] as u32 * a / 255) as u8;
            px[2] = (px[2] as u32 * a / 255) as u8;
            px[3] = 255;
        }
    }
}
