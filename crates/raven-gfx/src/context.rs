//! One GPU context shared by every renderer (single instance/device/queue).

use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub enum GfxError {
    #[error("no compatible GPU adapter found")]
    NoAdapter,
    #[error("device request failed: {0}")]
    Device(#[from] wgpu::RequestDeviceError),
    #[error("couldn't create surface: {0}")]
    Surface(#[from] wgpu::CreateSurfaceError),
    #[error("surface has no compatible format")]
    NoFormat,
}

/// Shared GPU resources. Create once, hand `Arc<GfxContext>` to every renderer.
pub struct GfxContext {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// Clamp-to-edge, linear — the sampler every texture uses.
    pub sampler: wgpu::Sampler,
}

impl GfxContext {
    /// A wgpu instance with the primary backends (needed before any surface).
    /// GL is included so WSLg's EGL → D3D12 path can outperform software Vulkan.
    pub fn new_instance() -> wgpu::Instance {
        wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY | wgpu::Backends::GL,
            flags: wgpu::InstanceFlags::empty(),
            ..Default::default()
        })
    }

    /// Wrap raw display/window handles into a wgpu surface.
    ///
    /// # Safety
    /// The handles must be live Wayland (or other backend) objects that outlive
    /// the returned surface.
    pub unsafe fn create_surface(
        instance: &wgpu::Instance,
        display: RawDisplayHandle,
        window: RawWindowHandle,
    ) -> Result<wgpu::Surface<'static>, GfxError> {
        let surface = unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: display,
                raw_window_handle: window,
            })?
        };
        Ok(surface)
    }

    /// Pick an adapter compatible with `surface` and request the device.
    pub fn init(
        instance: wgpu::Instance,
        surface: &wgpu::Surface,
        power: wgpu::PowerPreference,
    ) -> Result<Arc<Self>, GfxError> {
        for candidate in instance.enumerate_adapters(wgpu::Backends::all()) {
            let info = candidate.get_info();
            log::info!(
                "gpu available: {} ({:?}, {:?})",
                info.name,
                info.backend,
                info.device_type
            );
        }
        let mut forced: Option<wgpu::Adapter> = None;
        if let Ok(want) = std::env::var("RAVEN_GPU") {
            let want = want.to_lowercase();
            for candidate in instance.enumerate_adapters(wgpu::Backends::all()) {
                let info = candidate.get_info();
                let hay = format!("{} {:?}", info.name, info.backend).to_lowercase();
                if hay.contains(&want) {
                    log::info!("gpu override RAVEN_GPU={want} -> {}", info.name);
                    forced = Some(candidate);
                    break;
                }
            }
            if forced.is_none() {
                log::warn!("gpu override RAVEN_GPU={want} matched no adapter");
            }
        }
        let adapter = match forced {
            Some(a) => a,
            None => pollster::block_on(instance.request_adapter(
                &wgpu::RequestAdapterOptions {
                    power_preference: power,
                    compatible_surface: Some(surface),
                    force_fallback_adapter: false,
                },
            ))
            .ok_or(GfxError::NoAdapter)?,
        };
        let picked = adapter.get_info();
        log::info!("gpu using: {} ({:?})", picked.name, picked.backend);

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("raven device"),
                required_features: wgpu::Features::empty(),
                required_limits: adapter.limits(),
                memory_hints: Default::default(),
            },
            None,
        ))?;

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("raven sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        Ok(Arc::new(Self {
            instance,
            adapter,
            device,
            queue,
            sampler,
        }))
    }

    /// sRGB surface format if the adapter offers one; a surface the
    /// compositor has lost reports no formats, so fall back instead of
    /// indexing an empty list.
    pub fn surface_format(&self, surface: &wgpu::Surface) -> wgpu::TextureFormat {
        let caps = surface.get_capabilities(&self.adapter);
        caps.formats
            .iter()
            .find(|f| f.is_srgb())
            .copied()
            .or_else(|| caps.formats.first().copied())
            .unwrap_or(wgpu::TextureFormat::Rgba8UnormSrgb)
    }
}
