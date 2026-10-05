// UI pass: instanced SDF rounded rects (fill + border + soft shadow) and
// textured quads (image thumbnails, glyph atlas). Top-left origin, px units.

struct Target {
    size: vec2f,
    _pad: vec2f,
};
@group(0) @binding(0) var<uniform> viewport: Target;

struct RectInst {
    @location(0) rect: vec4f,   // x, y, w, h (px, top-left origin)
    @location(1) style: vec4f,  // radius, border, softness, shadow_blur
    @location(2) fill: vec4f,   // linear rgba
    @location(3) stroke: vec4f, // linear rgba
    @location(4) shadow: vec4f, // linear rgb, a (0 = none)
    @location(5) misc: vec4f,   // shadow_dx, shadow_dy, shear, _
};

struct QuadInst {
    @location(0) dst: vec4f,  // x, y, w, h
    @location(1) uv: vec4f,   // u0, v0, u1, v1
    @location(2) color: vec4f,
    @location(3) flags: vec4f, // x: glyph atlas (tint r channel), y: shear
};

fn corner(vi: u32) -> vec2f {
    switch vi {
        case 0u: { return vec2f(0.0, 0.0); }
        case 1u: { return vec2f(1.0, 0.0); }
        case 2u: { return vec2f(0.0, 1.0); }
        case 3u: { return vec2f(0.0, 1.0); }
        case 4u: { return vec2f(1.0, 0.0); }
        default: { return vec2f(1.0, 1.0); }
    }
}

fn to_clip(px: vec2f) -> vec4f {
    let ndc = vec2f(px.x / viewport.size.x * 2.0 - 1.0, 1.0 - px.y / viewport.size.y * 2.0);
    return vec4f(ndc, 0.0, 1.0);
}

struct VsRectOut {
    @builtin(position) pos: vec4f,
    @location(0) local: vec2f,
    @location(1) rect_size: vec2f,
    @location(2) style: vec4f,
    @location(3) fill: vec4f,
    @location(4) stroke: vec4f,
    @location(5) shadow: vec4f,
    @location(6) misc: vec4f,
};

@vertex
fn vs_rect(
    @builtin(vertex_index) vi: u32,
    inst: RectInst
) -> VsRectOut {
    var out: VsRectOut;
    let c = corner(vi);
    var px = inst.rect.xy + c * inst.rect.zw;
    px.x += inst.misc.z * (0.5 - c.y);
    out.pos = to_clip(px);
    out.local = c * inst.rect.zw;
    out.rect_size = inst.rect.zw;
    out.style = inst.style;
    out.fill = inst.fill;
    out.stroke = inst.stroke;
    out.shadow = inst.shadow;
    out.misc = inst.misc;
    return out;
}

fn sd_rounded_box(p: vec2f, b: vec2f, r: f32) -> f32 {
    let q = abs(p) - b + r;
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2f(0.0))) - r;
}

@fragment
fn fs_rect(in: VsRectOut) -> @location(0) vec4f {
    let half_size = in.rect_size * 0.5;
    let p = in.local - half_size;

    let radius = clamp(in.style.x, 0.0, min(half_size.x, half_size.y));
    let border = max(in.style.y, 0.0);
    let soft = max(in.style.z, 0.75);

    let d = sd_rounded_box(p, half_size, radius);
    let coverage = 1.0 - smoothstep(-soft, soft, d);

    var stroke_f = 0.0;
    if (border > 0.0) {
        stroke_f = smoothstep(-border - soft, -border + soft, d);
    }
    let col = mix(in.fill.rgb, in.stroke.rgb, stroke_f);
    var alpha = max(in.fill.a, in.stroke.a * stroke_f) * coverage;

    var rgb = col * alpha;
    if (in.shadow.w > 0.0) {
        let blur = max(in.style.w, 1.0);
        let sp = p - in.misc.xy;
        let sd = sd_rounded_box(sp, half_size, radius);
        let sh = in.shadow.w * (1.0 - smoothstep(-blur, blur, sd));
        let behind = sh * (1.0 - alpha);
        rgb += in.shadow.rgb * behind;
        alpha += behind;
    }
    if (alpha <= 0.0) {
        discard;
    }
    return vec4f(rgb / alpha, alpha);
}

struct VsQuadOut {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
    @location(1) color: vec4f,
    @location(2) flags: vec4f,
};

@vertex
fn vs_quad(
    @builtin(vertex_index) vi: u32,
    inst: QuadInst
) -> VsQuadOut {
    var out: VsQuadOut;
    let c = corner(vi);
    var px = inst.dst.xy + c * inst.dst.zw;
    px.x += inst.flags.y * (0.5 - c.y);
    out.pos = to_clip(px);
    out.uv = mix(inst.uv.xy, inst.uv.zw, c);
    out.color = inst.color;
    out.flags = inst.flags;
    return out;
}

@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var tex_sampler: sampler;

@fragment
fn fs_quad(in: VsQuadOut) -> @location(0) vec4f {
    let t = textureSample(tex, tex_sampler, in.uv);
    var rgb = t.rgb;
    var tex_a = t.a;
    if (in.flags.x > 0.5) {
        rgb = vec3f(t.r);
        tex_a = t.r;
    }
    let alpha = tex_a * in.color.a;
    if (alpha <= 0.0) {
        discard;
    }
    return vec4f(rgb * in.color.rgb, alpha);
}
