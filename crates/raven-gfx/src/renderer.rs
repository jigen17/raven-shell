//! Wallpaper transition renderer: two textures (A = on screen, B = incoming),
//! one fullscreen triangle, 20 effects driven by the 48-byte uniform block.

use crate::context::{GfxContext, GfxError};
use crate::image::{upload_rgba, upload_rgba_pair};
use raven_decode::DecodedImage;
use std::sync::Arc;
use std::time::Instant;

const SHADER: &str = include_str!("../shaders/transition.wgsl");
const DURATION: f32 = 1.2; // seconds for a full transition
const UNIFORM_SIZE: u64 = 48;

pub struct Renderer {
    ctx: Arc<GfxContext>,
    pub surface: wgpu::Surface<'static>,
    pub surface_config: wgpu::SurfaceConfiguration,
    pub size: (u32, u32),
    render_pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    bind_group_layout: wgpu::BindGroupLayout,
    // A = what's on screen at progress 0, B = what's coming (progress 1)
    view_a: wgpu::TextureView,
    view_b: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
    start: Instant,
    last_frame: Instant,
    pub progress: f32,
    target: f32,
    pub mode: u32,
    aspect_a: f32,
    aspect_b: f32,
    pub origin: [f32; 2],
}

fn make_bind_group(
    ctx: &GfxContext,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
    a: &wgpu::TextureView,
    b: &wgpu::TextureView,
) -> wgpu::BindGroup {
    ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("transition bind group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(a),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(b),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(&ctx.sampler),
            },
        ],
    })
}

/// A non-blocking present mode: pacing comes from the caller's own frame
/// callbacks, never from the swapchain waiting on the compositor. Fifo
/// (the default) can block `get_current_texture` indefinitely while the
/// compositor holds a buffer — the same trap as swap interval 1 in GL.
pub fn pick_present_mode(caps: &wgpu::SurfaceCapabilities) -> wgpu::PresentMode {
    use wgpu::PresentMode;
    if caps.present_modes.contains(&PresentMode::Mailbox) {
        PresentMode::Mailbox
    } else if caps.present_modes.contains(&PresentMode::Immediate) {
        PresentMode::Immediate
    } else {
        PresentMode::Fifo
    }
}

/// Configure `surface` without panicking: a surface the compositor has
/// temporarily lost reports empty capabilities, and wgpu validates the
/// config against them. Returns false when the configure was skipped.
pub fn configure_surface(
    surface: &wgpu::Surface<'_>,
    ctx: &GfxContext,
    config: &mut wgpu::SurfaceConfiguration,
) -> bool {
    let caps = surface.get_capabilities(&ctx.adapter);
    if caps.present_modes.is_empty() {
        return false;
    }
    config.present_mode = pick_present_mode(&caps);
    if !caps.formats.is_empty() && !caps.formats.contains(&config.format) {
        config.format = caps.formats[0];
    }
    // `Auto` never appears in the capability list, so a panel asking for it
    // used to land on `caps[0]` — usually `Opaque`, which composites every
    // transparent pixel as black (the long-standing "alpha renders black"
    // bug: rounded corners painted black wedges, scrims became solid).
    // The UI shader accumulates premultiplied output, so prefer exactly that.
    if !caps.alpha_modes.is_empty() && !caps.alpha_modes.contains(&config.alpha_mode) {
        config.alpha_mode = if caps
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else {
            caps.alpha_modes[0]
        };
        log::info!("surface alpha mode -> {:?}", config.alpha_mode);
    }
    surface.configure(&ctx.device, config);
    true
}

impl Renderer {
    /// Configure `surface` for `size` and build the transition pipeline.
    /// `initial` seeds both slots; `None` starts on solid black.
    pub fn new(
        ctx: Arc<GfxContext>,
        surface: wgpu::Surface<'static>,
        size: (u32, u32),
        initial: Option<&DecodedImage>,
    ) -> Result<Self, GfxError> {
        let surface_format = ctx.surface_format(&surface);
        let caps = surface.get_capabilities(&ctx.adapter);
        let mut surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width: size.0.max(1),
            height: size.1.max(1),
            present_mode: pick_present_mode(&caps),
            alpha_mode: caps
                .alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Auto),
            view_formats: vec![],
            desired_maximum_frame_latency: 3,
        };
        if !configure_surface(&surface, &ctx, &mut surface_config) {
            log::warn!("wallpaper surface configure skipped (no capabilities)");
        }

        // Both slots start with the same image: one upload, two views over
        // the same texture (half the VRAM of two full copies).
        let (view_a, view_b, aspect_a) = match initial {
            Some(img) => upload_rgba_pair(&ctx, img, "wallpaper")?,
            None => {
                let solid = DecodedImage {
                    rgba: vec![0, 0, 0, 255],
                    width: 1,
                    height: 1,
                };
                upload_rgba_pair(&ctx, &solid, "wallpaper")?
            }
        };
        let aspect_b = aspect_a;

        // time, progress, res(2), mode, aspect_a, aspect_b, _pad, cursor(2), _pad2
        let uniform_buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("transition uniforms"),
            size: UNIFORM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };

        let bind_group_layout =
            ctx.device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("transition layout"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Buffer {
                                ty: wgpu::BufferBindingType::Uniform,
                                has_dynamic_offset: false,
                                min_binding_size: None,
                            },
                            count: None,
                        },
                        tex_entry(1),
                        tex_entry(2),
                        wgpu::BindGroupLayoutEntry {
                            binding: 3,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                            count: None,
                        },
                    ],
                });

        let bind_group = make_bind_group(&ctx, &bind_group_layout, &uniform_buffer, &view_a, &view_b);

        let shader = ctx.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("transition"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });

        let pipeline_layout = ctx.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("transition pipeline layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        let render_pipeline = ctx
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("transition pipeline"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: "vs_main",
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: "fs_main",
                    targets: &[Some(wgpu::ColorTargetState {
                        format: surface_format,
                        blend: Some(wgpu::BlendState::REPLACE),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    unclipped_depth: false,
                    conservative: false,
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState {
                    count: 1,
                    mask: !0,
                    alpha_to_coverage_enabled: false,
                },
                multiview: None,
                cache: None,
            });

        Ok(Self {
            ctx,
            surface,
            surface_config,
            size,
            render_pipeline,
            uniform_buffer,
            bind_group_layout,
            view_a,
            view_b,
            bind_group,
            start: Instant::now(),
            last_frame: Instant::now(),
            progress: 0.0,
            target: 0.0,
            mode: 0,
            aspect_a,
            aspect_b,
            origin: [0.5, 0.5],
        })
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        if w > 0 && h > 0 {
            self.size = (w, h);
            self.surface_config.width = w;
            self.surface_config.height = h;
            if !configure_surface(&self.surface, &self.ctx, &mut self.surface_config) {
                log::warn!("wallpaper resize configure skipped (no capabilities)");
            }
        }
    }

    /// Upload `img` into the incoming slot, finalizing any transition in
    /// progress: whichever side is more visible becomes "current".
    fn load_incoming(&mut self, img: &DecodedImage) -> Result<(), GfxError> {
        let (view, aspect) = upload_rgba(&self.ctx, img, "wallpaper b")?;

        if self.progress > 0.5 {
            std::mem::swap(&mut self.view_a, &mut self.view_b);
            std::mem::swap(&mut self.aspect_a, &mut self.aspect_b);
        }

        self.view_b = view;
        self.aspect_b = aspect;
        self.bind_group = make_bind_group(
            &self.ctx,
            &self.bind_group_layout,
            &self.uniform_buffer,
            &self.view_a,
            &self.view_b,
        );
        Ok(())
    }

    /// Load `img` as the incoming wallpaper and start the transition.
    /// Decode errors happen *before* this call — on failure nothing changes.
    pub fn set_wallpaper(
        &mut self,
        img: &DecodedImage,
        mode: Option<u32>,
        origin: Option<[f32; 2]>,
    ) -> Result<(), GfxError> {
        self.load_incoming(img)?;

        if let Some(m) = mode {
            self.mode = m;
        }
        if let Some(o) = origin {
            self.origin = [o[0].clamp(0.0, 1.0), o[1].clamp(0.0, 1.0)];
        }

        self.progress = 0.0;
        self.target = 1.0;
        self.last_frame = Instant::now(); // don't count idle time as animation
        Ok(())
    }

    /// Load `img` and show it immediately: no transition, no extra frames.
    pub fn set_wallpaper_instant(&mut self, img: &DecodedImage) -> Result<(), GfxError> {
        self.load_incoming(img)?;
        self.progress = 1.0;
        self.target = 1.0;
        self.last_frame = Instant::now();
        Ok(())
    }

    /// Advance the animation. Returns true if another frame is needed.
    pub fn step(&mut self) -> bool {
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32();
        self.last_frame = now;
        if self.progress < self.target {
            self.progress = (self.progress + dt / DURATION).min(self.target);
        } else if self.progress > self.target {
            self.progress = (self.progress - dt / DURATION).max(self.target);
        }
        self.progress != self.target
    }

    pub fn is_animating(&self) -> bool {
        self.progress != self.target
    }

    /// Jump the transition to its final state without drawing — used when
    /// frame callbacks stop arriving (occluded surface) so animation state
    /// resolves while the shell keeps running.
    pub fn settle(&mut self) {
        self.progress = self.target;
    }

    /// Draw one frame. Caller handles Lost/Outdated (resize + retry) like the
    /// original loop does.
    pub fn draw_frame(&mut self) -> Result<(), wgpu::SurfaceError> {
        let mut bytes = [0u8; 48];
        let put = |bytes: &mut [u8], i: usize, b: [u8; 4]| {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&b)
        };
        put(
            &mut bytes,
            0,
            self.start.elapsed().as_secs_f32().to_ne_bytes(),
        );
        put(&mut bytes, 1, self.progress.to_ne_bytes());
        put(&mut bytes, 2, (self.size.0 as f32).to_ne_bytes());
        put(&mut bytes, 3, (self.size.1 as f32).to_ne_bytes());
        put(&mut bytes, 4, self.mode.to_ne_bytes());
        put(&mut bytes, 5, self.aspect_a.to_ne_bytes());
        put(&mut bytes, 6, self.aspect_b.to_ne_bytes());
        put(&mut bytes, 8, self.origin[0].to_ne_bytes());
        put(&mut bytes, 9, self.origin[1].to_ne_bytes());
        self.ctx
            .queue
            .write_buffer(&self.uniform_buffer, 0, &bytes);

        let output = self.surface.get_current_texture()?;
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder =
            self.ctx
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("transition encoder"),
                });

        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("transition pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rpass.set_pipeline(&self.render_pipeline);
            rpass.set_bind_group(0, &self.bind_group, &[]);
            rpass.draw(0..3, 0..1);
        }

        self.ctx.queue.submit(std::iter::once(encoder.finish()));
        output.present();
        Ok(())
    }
}
