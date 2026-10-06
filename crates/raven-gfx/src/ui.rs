//! Immediate-mode UI pass: a `DrawList` of SDF rounded rects and textured
//! quads, rendered in batched instanced draws. Top-left pixel coordinates.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use raven_core::color::Color;
use raven_core::geometry::{PxRect, Rect};

use crate::context::GfxContext;

const SHADER: &str = include_str!("../shaders/ui.wgsl");
const INSTANCE_ALIGN: u64 = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureId(u32);

impl TextureId {
    /// Slot every `UiRenderer` reserves for the shared text atlas. The
    /// glyph atlas is process-global while texture ids are per-renderer —
    /// pinning it to the same slot everywhere means a draw command is
    /// valid on any surface that flushes before rendering (which all do).
    pub const SHARED: TextureId = TextureId(0);
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct RectInstance {
    pub rect: [f32; 4],
    pub style: [f32; 4],
    pub fill: [f32; 4],
    pub stroke: [f32; 4],
    pub shadow: [f32; 4],
    pub misc: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct QuadInstance {
    pub dst: [f32; 4],
    pub uv: [f32; 4],
    pub color: [f32; 4],
    pub flags: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
pub struct Shadow {
    pub offset: [f32; 2],
    pub blur: f32,
    pub color: Color,
}

#[derive(Clone, Copy, Debug)]
pub enum DrawCmd {
    Rect(RectInstance),
    Quad {
        tex: TextureId,
        quad: QuadInstance,
    },
    Scissor(Option<PxRect>),
}

#[derive(Default, Debug)]
pub struct DrawList {
    pub cmds: Vec<DrawCmd>,
}

/// Shared shape of every rect command — named fields instead of a stack
/// of positional floats at each call site, mirroring the GPU instance.
struct RectShape {
    fill: Color,
    radius: f32,
    border: f32,
    stroke: Color,
    shadow: Option<Shadow>,
    shear: f32,
}

impl RectShape {
    fn filled(fill: Color, radius: f32, shear: f32) -> Self {
        Self {
            fill,
            radius,
            border: 0.0,
            stroke: Color::TRANSPARENT,
            shadow: None,
            shear,
        }
    }

    fn stroked(stroke: Color, radius: f32, border: f32, shear: f32) -> Self {
        Self {
            fill: Color::TRANSPARENT,
            radius,
            border,
            stroke,
            shadow: None,
            shear,
        }
    }
}

impl DrawList {
    pub fn clear(&mut self) {
        self.cmds.clear();
    }

    pub fn len(&self) -> usize {
        self.cmds.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cmds.is_empty()
    }

    pub fn fill_rect(&mut self, r: Rect, color: Color, radius: f32) {
        self.push_rect(r, RectShape::filled(color, radius, 0.0));
    }

    pub fn fill_rect_shear(&mut self, r: Rect, color: Color, radius: f32, shear: f32) {
        self.push_rect(r, RectShape::filled(color, radius, shear));
    }

    pub fn stroke_rect(&mut self, r: Rect, color: Color, radius: f32, width: f32) {
        self.push_rect(r, RectShape::stroked(color, radius, width, 0.0));
    }

    pub fn stroke_rect_shear(
        &mut self,
        r: Rect,
        color: Color,
        radius: f32,
        width: f32,
        shear: f32,
    ) {
        self.push_rect(r, RectShape::stroked(color, radius, width, shear));
    }

    pub fn panel(
        &mut self,
        r: Rect,
        fill: Color,
        radius: f32,
        border_width: f32,
        border_color: Color,
        shadow: Option<Shadow>,
    ) {
        self.push_rect(
            r,
            RectShape {
                fill,
                radius,
                border: border_width,
                stroke: border_color,
                shadow,
                shear: 0.0,
            },
        );
    }

    fn push_rect(&mut self, r: Rect, shape: RectShape) {
        let (shadow_rgba, misc) = match shape.shadow {
            Some(s) => {
                let lin = s.color.to_linear();
                (
                    [lin[0], lin[1], lin[2], lin[3]],
                    [s.offset[0], s.offset[1], shape.shear, 0.0],
                )
            }
            None => ([0.0; 4], [0.0, 0.0, shape.shear, 0.0]),
        };
        self.cmds.push(DrawCmd::Rect(RectInstance {
            rect: [r.x, r.y, r.w, r.h],
            style: [
                shape.radius,
                shape.border,
                1.0,
                shape.shadow.map(|s| s.blur).unwrap_or(0.0),
            ],
            fill: shape.fill.to_linear(),
            stroke: shape.stroke.to_linear(),
            shadow: shadow_rgba,
            misc,
        }));
    }

    pub fn quad(&mut self, tex: TextureId, dst: Rect, uv: [f32; 4], color: Color) {
        self.push_quad(tex, dst, uv, color, 0.0, false);
    }

    pub fn quad_shear(&mut self, tex: TextureId, dst: Rect, uv: [f32; 4], color: Color, shear: f32) {
        self.push_quad(tex, dst, uv, color, shear, false);
    }

    pub fn image(&mut self, tex: TextureId, dst: Rect) {
        self.quad(tex, dst, [0.0, 0.0, 1.0, 1.0], Color::WHITE);
    }

    pub fn image_shear(&mut self, tex: TextureId, dst: Rect, shear: f32) {
        self.quad_shear(tex, dst, [0.0, 0.0, 1.0, 1.0], Color::WHITE, shear);
    }

    pub fn glyph(&mut self, tex: TextureId, dst: Rect, uv: [f32; 4], color: Color) {
        self.push_quad(tex, dst, uv, color, 0.0, true);
    }

    fn push_quad(
        &mut self,
        tex: TextureId,
        dst: Rect,
        uv: [f32; 4],
        color: Color,
        shear: f32,
        glyph: bool,
    ) {
        self.cmds.push(DrawCmd::Quad {
            tex,
            quad: QuadInstance {
                dst: [dst.x, dst.y, dst.w, dst.h],
                uv,
                color: color.to_linear(),
                flags: [glyph as u32 as f32, shear, 0.0, 0.0],
            },
        });
    }

    pub fn set_scissor(&mut self, area: Option<PxRect>) {
        self.cmds.push(DrawCmd::Scissor(area));
    }
}

pub struct UiRenderer {
    ctx: Arc<GfxContext>,
    rect_pipeline: wgpu::RenderPipeline,
    quad_pipeline: wgpu::RenderPipeline,
    uniform: wgpu::Buffer,
    uniform_bind: wgpu::BindGroup,
    texture_layout: wgpu::BindGroupLayout,
    textures: HashMap<TextureId, TexSlot>,
    next_tex: u32,
    /// Stable per-renderer identity (the shared atlas tracks which
    /// renderers have received a given atlas version).
    rid: u64,
    instances: wgpu::Buffer,
    instance_capacity: u64,
    cursor: u64,
}

static NEXT_RID: AtomicU64 = AtomicU64::new(1);

struct TexSlot {
    texture: Option<wgpu::Texture>,
    bind: wgpu::BindGroup,
}

impl UiRenderer {
    pub fn new(ctx: Arc<GfxContext>, format: wgpu::TextureFormat) -> Self {
        let target_layout = ctx.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ui target layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let texture_layout = ctx.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ui texture layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let uniform = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ui target uniform"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_bind = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ui target bind"),
            layout: &target_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });

        let module = ctx.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ui shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });

        let layout = ctx.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ui layout"),
            bind_group_layouts: &[&target_layout, &texture_layout],
            push_constant_ranges: &[],
        });

        // `fs_rect` samples nothing — a layout without the texture group lets
        // rect runs draw without a bind group at index 1.
        let rect_layout = ctx.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ui rect layout"),
            bind_group_layouts: &[&target_layout],
            push_constant_ranges: &[],
        });

        // Straight-alpha shader in, premultiplied-alpha surface out: color
        // over-blends by src.a, coverage accumulates as a proper `over`.
        let blend = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::SrcAlpha,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
        };
        let target_state = |format| {
            Some(wgpu::ColorTargetState {
                format,
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            })
        };

        let rect_stride = std::mem::size_of::<RectInstance>() as u64;
        let rect_pipeline = ctx.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ui rect pipeline"),
            layout: Some(&rect_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: "vs_rect",
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: rect_stride,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: "fs_rect",
                compilation_options: Default::default(),
                targets: &[target_state(format)],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let quad_stride = std::mem::size_of::<QuadInstance>() as u64;
        let quad_pipeline = ctx.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ui quad pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: "vs_quad",
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: quad_stride,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: "fs_quad",
                compilation_options: Default::default(),
                targets: &[target_state(format)],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let instance_capacity = 64 * 1024;
        let instances = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ui instances"),
            size: instance_capacity,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            ctx,
            rect_pipeline,
            quad_pipeline,
            uniform,
            uniform_bind,
            texture_layout,
            textures: HashMap::new(),
            // id 0 is SHARED (the text atlas) — see TextureId::SHARED
            next_tex: 1,
            rid: NEXT_RID.fetch_add(1, Ordering::Relaxed),
            instances,
            instance_capacity,
            cursor: 0,
        }
    }

    /// This renderer's stable identity, for cross-renderer caches keyed
    /// by renderer (the shared text atlas upload map).
    pub fn rid(&self) -> u64 {
        self.rid
    }

    pub fn register_texture(&mut self, view: &wgpu::TextureView) -> TextureId {
        let id = TextureId(self.next_tex);
        self.next_tex += 1;
        let bind = self.ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ui texture bind"),
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.ctx.sampler),
                },
            ],
        });
        self.textures.insert(id, TexSlot { texture: None, bind });
        id
    }

    /// Create (or refresh in place) an RGBA texture owned by the renderer.
    /// `id = None` allocates a new slot; an existing slot keeps its id stable
    /// across resizes, so draw commands referencing it stay valid.
    pub fn upsert_rgba(
        &mut self,
        id: Option<TextureId>,
        label: &str,
        width: u32,
        height: u32,
        bytes: &[u8],
    ) -> TextureId {
        let (id, needs_new) = match id {
            Some(existing) => {
                let needs = match self.textures.get(&existing) {
                    Some(slot) => slot
                        .texture
                        .as_ref()
                        .is_none_or(|t| t.size().width != width || t.size().height != height),
                    None => true,
                };
                (existing, needs)
            }
            None => {
                let id = TextureId(self.next_tex);
                self.next_tex += 1;
                (id, true)
            }
        };

        if needs_new {
            let texture = self.ctx.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            let bind = self.ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ui texture bind"),
                layout: &self.texture_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.ctx.sampler),
                    },
                ],
            });
            self.textures.insert(id, TexSlot {
                texture: Some(texture),
                bind,
            });
        }
        if let Some(slot) = self.textures.get(&id) {
            let texture = slot
                .texture
                .as_ref()
                .expect("upsert target must own a texture");
            self.ctx.queue.write_texture(
                wgpu::ImageCopyTexture {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                bytes,
                wgpu::ImageDataLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * width),
                    rows_per_image: None,
                },
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
        }
        id
    }

    pub fn unregister_texture(&mut self, id: TextureId) {
        self.textures.remove(&id);
    }

    /// Grow the instance buffer *before* any staging happens. Replacing it
    /// mid-frame would orphan data already staged at earlier offsets.
    fn ensure_capacity(&mut self, size: u64) {
        if size > self.instance_capacity {
            self.instance_capacity = (size * 2).max(64 * 1024);
            self.instances = self.ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ui instances"),
                size: self.instance_capacity,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
    }

    fn stage(&mut self, bytes: &[u8]) -> u64 {
        let mut offset = self.cursor.next_multiple_of(INSTANCE_ALIGN);
        if offset + bytes.len() as u64 > self.instance_capacity {
            self.instance_capacity = ((offset + bytes.len() as u64) * 2).max(64 * 1024);
            self.instances = self.ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ui instances"),
                size: self.instance_capacity,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            offset = 0;
        }
        self.ctx
            .queue
            .write_buffer(&self.instances, offset, bytes);
        self.cursor = offset + bytes.len() as u64;
        offset
    }

    /// Draw one frame into `target` (clears to transparent first).
    pub fn render(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: (u32, u32),
        cmds: &[DrawCmd],
    ) {
        self.cursor = 0;
        self.ctx.queue.write_buffer(
            &self.uniform,
            0,
            bytemuck::cast_slice(&[size.0 as f32, size.1 as f32, 0.0f32, 0.0]),
        );

        #[derive(Clone, Copy)]
        enum Run {
            Scissor(Option<PxRect>),
            Rects { offset: u64, count: u32 },
            Quads { tex: TextureId, offset: u64, count: u32 },
        }
        enum Batch {
            Scissor(Option<PxRect>),
            Rects(Vec<RectInstance>),
            Quads(TextureId, Vec<QuadInstance>),
        }

        let mut batches: Vec<Batch> = Vec::new();
        let mut i = 0;
        while i < cmds.len() {
            match &cmds[i] {
                DrawCmd::Scissor(area) => {
                    batches.push(Batch::Scissor(*area));
                    i += 1;
                }
                DrawCmd::Rect(_) => {
                    let mut data: Vec<RectInstance> = Vec::new();
                    while let Some(DrawCmd::Rect(r)) = cmds.get(i) {
                        data.push(*r);
                        i += 1;
                    }
                    batches.push(Batch::Rects(data));
                }
                DrawCmd::Quad { tex, .. } => {
                    let tex_id = *tex;
                    let mut data: Vec<QuadInstance> = Vec::new();
                    loop {
                        match cmds.get(i) {
                            Some(DrawCmd::Quad { tex, quad }) if *tex == tex_id => {
                                data.push(*quad);
                                i += 1;
                            }
                            _ => break,
                        }
                    }
                    batches.push(Batch::Quads(tex_id, data));
                }
            }
        }

        let rect_stride = std::mem::size_of::<RectInstance>() as u64;
        let quad_stride = std::mem::size_of::<QuadInstance>() as u64;
        let mut cursor = 0u64;
        for b in &batches {
            let len = match b {
                Batch::Rects(d) => d.len() as u64 * rect_stride,
                Batch::Quads(_, d) => d.len() as u64 * quad_stride,
                Batch::Scissor(_) => 0,
            };
            if len > 0 {
                cursor = cursor.next_multiple_of(INSTANCE_ALIGN);
                cursor += len;
            }
        }
        self.ensure_capacity(cursor);

        let mut runs: Vec<Run> = Vec::new();
        for b in batches {
            match b {
                Batch::Scissor(area) => runs.push(Run::Scissor(area)),
                Batch::Rects(data) => {
                    let offset = self.stage(bytemuck::cast_slice(&data));
                    runs.push(Run::Rects {
                        offset,
                        count: data.len() as u32,
                    });
                }
                Batch::Quads(tex, data) => {
                    let offset = self.stage(bytemuck::cast_slice(&data));
                    runs.push(Run::Quads {
                        tex,
                        offset,
                        count: data.len() as u32,
                    });
                }
            }
        }

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ui pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });

        let mut scissor_set: Option<Option<PxRect>> = None;
        for run in &runs {
            match run {
                Run::Scissor(area) => {
                    if scissor_set != Some(*area) {
                        let (w, h) = size;
                        let (x, y, sw, sh) = match area {
                            Some(r) => (
                                r.x.min(w),
                                r.y.min(h),
                                r.w.min(w.saturating_sub(r.x)),
                                r.h.min(h.saturating_sub(r.y)),
                            ),
                            None => (0, 0, w, h),
                        };
                        pass.set_scissor_rect(x, y, sw.max(1), sh.max(1));
                        scissor_set = Some(*area);
                    }
                }
                Run::Rects { offset, count } => {
                    pass.set_pipeline(&self.rect_pipeline);
                    pass.set_bind_group(0, &self.uniform_bind, &[]);
                    pass.set_vertex_buffer(0, self.instances.slice(*offset..));
                    pass.draw(0..6, 0..*count);
                }
                Run::Quads { tex, offset, count } => {
                    let slot = self
                        .textures
                        .get(tex)
                        .expect("quad references unregistered texture");
                    pass.set_pipeline(&self.quad_pipeline);
                    pass.set_bind_group(0, &self.uniform_bind, &[]);
                    pass.set_bind_group(1, &slot.bind, &[]);
                    pass.set_vertex_buffer(0, self.instances.slice(*offset..));
                    pass.draw(0..6, 0..*count);
                }
            }
        }
    }
}
