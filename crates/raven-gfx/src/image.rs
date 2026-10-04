//! Pixel upload: decoded RGBA → wgpu texture.

use crate::context::{GfxContext, GfxError};
use raven_decode::DecodedImage;

fn create_texture(
    ctx: &GfxContext,
    img: &DecodedImage,
    label: &str,
) -> Result<(wgpu::Texture, f32), GfxError> {
    let size = wgpu::Extent3d {
        width: img.width.max(1),
        height: img.height.max(1),
        depth_or_array_layers: 1,
    };

    let tex = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });

    ctx.queue.write_texture(
        wgpu::ImageCopyTexture {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &img.rgba,
        wgpu::ImageDataLayout {
            offset: 0,
            bytes_per_row: Some(4 * size.width),
            rows_per_image: Some(size.height),
        },
        size,
    );

    Ok((tex, size.width as f32 / size.height as f32))
}

/// Upload an RGBA8 image as a texture view. Returns (view, aspect ratio).
pub fn upload_rgba(
    ctx: &GfxContext,
    img: &DecodedImage,
    label: &str,
) -> Result<(wgpu::TextureView, f32), GfxError> {
    let (tex, aspect) = create_texture(ctx, img, label)?;
    Ok((tex.create_view(&Default::default()), aspect))
}

/// Upload once into a single texture, returning two views over it — for the
/// renderer's A/B slots when both start on the same image (halves the VRAM).
pub fn upload_rgba_pair(
    ctx: &GfxContext,
    img: &DecodedImage,
    label: &str,
) -> Result<(wgpu::TextureView, wgpu::TextureView, f32), GfxError> {
    let (tex, aspect) = create_texture(ctx, img, label)?;
    Ok((
        tex.create_view(&Default::default()),
        tex.create_view(&Default::default()),
        aspect,
    ))
}

/// A 1×1 solid-color texture — used as the empty/idle slot.
pub fn upload_solid(ctx: &GfxContext, rgba: [u8; 4]) -> (wgpu::TextureView, f32) {
    let img = DecodedImage {
        rgba: rgba.to_vec(),
        width: 1,
        height: 1,
    };
    upload_rgba(ctx, &img, "solid").expect("1x1 solid texture cannot fail")
}
