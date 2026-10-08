struct Uniforms {
    time: f32,
    progress: f32,
    resolution: vec2<f32>,
    mode: u32,
    aspect_a: f32,
    aspect_b: f32,
    _pad: f32,
    cursor: vec2<f32>,   // normalized [0..1], top-left origin
    _pad2: vec2<f32>,    // keeps the struct at 48 bytes
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var tex_a: texture_2d<f32>;
@group(0) @binding(2) var tex_b: texture_2d<f32>;
@group(0) @binding(3) var samp: sampler;

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    var p = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    return vec4<f32>(p[i], 0.0, 1.0);
}

// "Cover" fit: fill the window, crop whatever overflows
fn cover(uv: vec2<f32>, image_aspect: f32) -> vec2<f32> {
    let win_aspect = u.resolution.x / u.resolution.y;
    if (win_aspect > image_aspect) {
        return vec2<f32>(uv.x, (uv.y - 0.5) * (image_aspect / win_aspect) + 0.5);
    }
    return vec2<f32>((uv.x - 0.5) * (win_aspect / image_aspect) + 0.5, uv.y);
}

fn sample_a(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(tex_a, samp, cover(uv, u.aspect_a), 0.0);
}

fn sample_b(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(tex_b, samp, cover(uv, u.aspect_b), 0.0);
}

fn hash(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453);
}

// Hex grid helpers. Returns local position inside the nearest hex (xy)
// and the cell id (zw) for a point in grid space.
fn hex_cell(p: vec2<f32>) -> vec4<f32> {
    let r = vec2<f32>(1.0, 1.7320508);
    let h = r * 0.5;
    let a = p - r * floor(p / r) - h;
    let pb = p - h;
    let b = pb - r * floor(pb / r) - h;
    var gv = b;
    if (dot(a, a) < dot(b, b)) {
        gv = a;
    }
    return vec4<f32>(gv, p - gv);
}

// Hexagonal distance: 0.5 at the flat edges of a unit hex
fn hex_dist(p: vec2<f32>) -> f32 {
    let q = abs(p);
    return max(dot(q, normalize(vec2<f32>(1.0, 1.7320508))), q.x);
}

// Hexagonal distance metric (hex-shaped "circles") for cursor reveals
fn hex_metric(p: vec2<f32>) -> f32 {
    let q = abs(p);
    return max(q.x * 0.57735 + q.y, q.x * 1.1547);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = pos.xy / u.resolution;
    let p = u.progress;
    let win_aspect = u.resolution.x / u.resolution.y;

    // guarantee a clean image at both end points of every transition
    if (p <= 0.0) {
        return sample_a(uv);
    }
    if (p >= 1.0) {
        return sample_b(uv);
    }

    // 0: crossfade
    if (u.mode == 0u) {
        return mix(sample_a(uv), sample_b(uv), p);
    }

    // 1: soft wipe, left to right
    if (u.mode == 1u) {
        let edge = mix(-0.05, 1.12, p);
        let b_amount = 1.0 - smoothstep(edge - 0.05, edge + 0.05, uv.x);
        return mix(sample_a(uv), sample_b(uv), b_amount);
    }

    // 2: circle reveal expanding from the click position
    if (u.mode == 2u) {
        let st = vec2<f32>(uv.x * win_aspect, uv.y);
        let center = vec2<f32>(u.cursor.x * win_aspect, u.cursor.y);
        let max_d = max(
            length(center),
            max(
                length(center - vec2<f32>(win_aspect, 0.0)),
                max(
                    length(center - vec2<f32>(0.0, 1.0)),
                    length(center - vec2<f32>(win_aspect, 1.0))
                )
            )
        );
        let d = length(st - center) / max_d;
        let r = mix(-0.03, 1.1, p);
        let b_amount = 1.0 - smoothstep(r - 0.02, r + 0.02, d);
        return mix(sample_a(uv), sample_b(uv), b_amount);
    }

    // 3: noise dissolve (square cells)
    if (u.mode == 3u) {
        let cell = floor(uv * vec2<f32>(win_aspect, 1.0) * 60.0);
        // finish the swap slightly early so no stray squares survive at 0.98
        let pp = clamp(p / 0.92, 0.0, 1.0);
        let b_amount = step(hash(cell), pp);
        return mix(sample_a(uv), sample_b(uv), b_amount);
    }

    // 4: pixelate: blocks grow toward the middle, then shrink back to
    // sub-pixel size so the image resolves at full detail
    if (u.mode == 4u) {
        let s = sin(p * 3.14159265);
        let base = mix(600.0, 20.0, s);
        let e = max(smoothstep(0.9, 1.0, p), 1.0 - smoothstep(0.0, 0.1, p));
        let cells = max(base, mix(1.0, 16384.0, e));
        let q = (floor(uv * cells) + vec2<f32>(0.5)) / cells;
        return mix(sample_a(q), sample_b(q), smoothstep(0.4, 0.6, p));
    }

    // 5: hexagonal: hex cells open up to image B, sweeping out from the
    // click position with a little random jitter per cell
    if (u.mode == 5u) {
        let density = 18.0; // hex cells across the window height
        let gp = uv * vec2<f32>(win_aspect, 1.0) * density;
        let hc = hex_cell(gp);
        let local = hc.xy;
        let id = hc.zw;

        // distance of this cell's centre from the click position, 0..1
        let center = vec2<f32>(u.cursor.x * win_aspect, u.cursor.y);
        let cell_pos = id / density;
        let max_d = max(
            length(center),
            max(
                length(center - vec2<f32>(win_aspect, 0.0)),
                max(
                    length(center - vec2<f32>(0.0, 1.0)),
                    length(center - vec2<f32>(win_aspect, 1.0))
                )
            )
        );
        let dist_n = clamp(length(cell_pos - center) / max_d, 0.0, 1.0);

        // per-cell start delay: mostly radial, partly random
        let delay = 0.7 * dist_n + 0.3 * hash(id);
        let k = clamp((p - delay * 0.5) / 0.4, 0.0, 1.0);

        // hex grows from nothing to slightly past the cell edge (0.5)
        let r = mix(-0.03, 0.56, k);
        let b_amount = 1.0 - smoothstep(r - 0.02, r + 0.02, hex_dist(local));
        return mix(sample_a(uv), sample_b(uv), b_amount);
    }

    // 6: hex-shaped reveal expanding from the cursor
    if (u.mode == 6u) {
        let st = vec2<f32>(uv.x * win_aspect, uv.y);
        let center = vec2<f32>(u.cursor.x * win_aspect, u.cursor.y);

        let max_dist = max(
            hex_metric(center),
            max(
                hex_metric(center - vec2<f32>(win_aspect, 0.0)),
                max(
                    hex_metric(center - vec2<f32>(0.0, 1.0)),
                    hex_metric(center - vec2<f32>(win_aspect, 1.0))
                )
            )
        );

        let dist = hex_metric(st - center);
        let radius = p * max_dist * 1.05;
        let mask = step(radius, dist); // 1 = still A, 0 = B
        return mix(sample_b(uv), sample_a(uv), mask);
    }

    // 7: circle that collapses toward the cursor (B closes in from the edges)
    if (u.mode == 7u) {
        let st = vec2<f32>(uv.x * win_aspect, uv.y);
        let center = vec2<f32>(u.cursor.x * win_aspect, u.cursor.y);

        let max_dist = max(
            length(center),
            max(
                length(center - vec2<f32>(win_aspect, 0.0)),
                max(
                    length(center - vec2<f32>(0.0, 1.0)),
                    length(center - vec2<f32>(win_aspect, 1.0))
                )
            )
        );

        let dist = length(st - center);
        let radius = max(1.0 - p * 1.05, 0.0) * max_dist;
        let mask = step(radius, dist); // 1 = B (outside the circle), 0 = A
        return mix(sample_a(uv), sample_b(uv), mask);
    }

    // 8: digital glitch: horizontal slice displacement + RGB channel split
    if (u.mode == 8u) {
        let k = sin(clamp(p * 1.06, 0.0, 1.0) * 3.14159265); // settles before the end
        let t = floor(u.time * 16.0);
        let slice = floor(uv.y * 32.0);
        let gate = step(0.7, hash(vec2<f32>(slice, t)));
        let off = (hash(vec2<f32>(slice + 41.0, t)) - 0.5) * 0.3 * k * gate;
        let guv = vec2<f32>(uv.x + off, uv.y);
        let split = 0.015 * k;
        let a = sample_a(guv);
        let b = sample_b(guv);
        let a2 = vec4<f32>(
            sample_a(guv + vec2<f32>(split, 0.0)).r,
            a.g,
            sample_a(guv - vec2<f32>(split, 0.0)).b,
            a.a,
        );
        let b2 = vec4<f32>(
            sample_b(guv + vec2<f32>(split, 0.0)).r,
            b.g,
            sample_b(guv - vec2<f32>(split, 0.0)).b,
            b.a,
        );
        return mix(a2, b2, smoothstep(0.35, 0.65, p));
    }

    // 9: twirl around the click position
    if (u.mode == 9u) {
        let center = u.cursor;
        let d = vec2<f32>((uv.x - center.x) * win_aspect, uv.y - center.y);
        let dist = length(d);
        let k = sin(clamp(p * 1.06, 0.0, 1.0) * 3.14159265);
        let angle = k * 7.0 * exp(-dist * 4.5);
        let cs = cos(angle);
        let sn = sin(angle);
        let rd = vec2<f32>(d.x * cs - d.y * sn, d.x * sn + d.y * cs);
        let warped = vec2<f32>(rd.x / win_aspect + center.x, rd.y + center.y);
        return mix(sample_a(warped), sample_b(warped), p);
    }

    // 10: zoom crossfade: A pushes in while B pulls back
    if (u.mode == 10u) {
        let wa = (uv - vec2<f32>(0.5)) / mix(1.0, 1.4, p) + vec2<f32>(0.5);
        let wb = (uv - vec2<f32>(0.5)) / mix(0.65, 1.0, p) + vec2<f32>(0.5);
        return mix(sample_a(wa), sample_b(wb), p);
    }

    // 11: ripple reveal from the click position, refracting along the wavefront
    if (u.mode == 11u) {
        let st = vec2<f32>(uv.x * win_aspect, uv.y);
        let center = vec2<f32>(u.cursor.x * win_aspect, u.cursor.y);
        let max_dist = max(
            length(center),
            max(
                length(center - vec2<f32>(win_aspect, 0.0)),
                max(
                    length(center - vec2<f32>(0.0, 1.0)),
                    length(center - vec2<f32>(win_aspect, 1.0))
                )
            )
        );
        let dv = st - center;
        let dist = length(dv);
        let dir = dv / max(dist, 1e-4);
        let k = sin(p * 3.14159265);
        let wob = sin(dist * 40.0 - p * 20.0) * 0.02;
        let radius = p * max_dist * 1.15;
        let b_amount = 1.0 - smoothstep(radius - 0.02, radius + 0.02, dist + wob);
        let ring = exp(-abs(dist - radius) * 14.0) * sin((dist - radius) * 50.0) * 0.03 * k;
        let warped = uv + vec2<f32>(dir.x * ring / win_aspect, dir.y * ring);
        return mix(sample_a(warped), sample_b(warped), b_amount);
    }

    // 12: venetian blinds, each slat opening from its centre
    if (u.mode == 12u) {
        let n = 22.0;
        let idx = floor(uv.y * n);
        let local = fract(uv.y * n);
        let delay = hash(vec2<f32>(idx, 7.0)) * 0.35;
        let k = clamp((p - delay) / 0.65, 0.0, 1.0);
        let edge = abs(local - 0.5) * 2.0;
        let t = k * 1.5 - 0.25;
        let b_amount = 1.0 - smoothstep(t - 0.12, t + 0.12, edge);
        return mix(sample_a(uv), sample_b(uv), b_amount);
    }

    // 13: liquid wave wipe, left to right
    if (u.mode == 13u) {
        let edge = mix(-0.2, 1.2, p);
        let w = sin(uv.y * 9.0 + p * 12.566) * 0.06 + sin(uv.y * 23.0 - p * 7.0) * 0.03;
        let b_amount = 1.0 - smoothstep(edge - 0.05, edge + 0.05, uv.x + w);
        return mix(sample_a(uv), sample_b(uv), b_amount);
    }

    // 14: clock sweep: a hand rotates around the click position
    if (u.mode == 14u) {
        let center = u.cursor;
        let d = vec2<f32>((uv.x - center.x) * win_aspect, uv.y - center.y);
        let a = atan2(d.y, d.x) + 3.14159265; // 0..2pi
        let sweep = p * 6.8; // finishes before p reaches 1
        let b_amount = 1.0 - smoothstep(sweep - 0.04, sweep + 0.04, a);
        return mix(sample_a(uv), sample_b(uv), b_amount);
    }

    // 15: spiral arms sweeping out from the click position
    if (u.mode == 15u) {
        let center = u.cursor;
        let d = vec2<f32>((uv.x - center.x) * win_aspect, uv.y - center.y);
        let dist = length(d);
        let ang = atan2(d.y, d.x) + 3.14159265;
        let s = fract(ang * 0.4774648 + dist * 2.0 + p * 2.0); // 3 turns
        let thr = p * 1.2 - 0.1; // overshoot so both ends are clean
        let b_amount = 1.0 - smoothstep(thr - 0.08, thr + 0.08, s);
        return mix(sample_a(uv), sample_b(uv), b_amount);
    }

    // 16: checkerboard cells blooming outward from the click position
    if (u.mode == 16u) {
        let density = 24.0;
        let gp = uv * vec2<f32>(win_aspect, 1.0) * density;
        let id = floor(gp);
        let cell_pos = (id + vec2<f32>(0.5)) / density;
        let center = vec2<f32>(u.cursor.x * win_aspect, u.cursor.y);
        let max_d = max(
            length(center),
            max(
                length(center - vec2<f32>(win_aspect, 0.0)),
                max(
                    length(center - vec2<f32>(0.0, 1.0)),
                    length(center - vec2<f32>(win_aspect, 1.0))
                )
            )
        );
        let dist_n = clamp(length(cell_pos - center) / max_d, 0.0, 1.0);
        let parity = id.x + id.y;
        let check = parity - 2.0 * floor(parity * 0.5);
        let delay = dist_n * 0.7 + check * 0.15;
        let k = clamp((p - delay * 0.7) / 0.3, 0.0, 1.0);
        let local = fract(gp) - vec2<f32>(0.5);
        let edge = max(abs(local.x), abs(local.y)) * 2.0;
        let r = k * 1.3 - 0.15;
        let b_amount = 1.0 - smoothstep(r - 0.1, r + 0.1, edge);
        return mix(sample_a(uv), sample_b(uv), b_amount);
    }

    // 17: defocus: focus pulls from A to B through a blur
    if (u.mode == 17u) {
        let k = sin(p * 3.14159265);
        let rad = 0.018 * k;
        var sa = vec4<f32>(0.0);
        var sb = vec4<f32>(0.0);
        for (var i = 0u; i < 9u; i = i + 1u) {
            let ang = f32(i) * 0.6981317 + p * 6.2831853;
            let rr = rad * (0.55 + 0.45 * fract(f32(i) * 0.381966));
            let o = vec2<f32>(cos(ang) / win_aspect, sin(ang)) * rr;
            sa = sa + sample_a(uv + o);
            sb = sb + sample_b(uv + o);
        }
        return mix(sa / 9.0, sb / 9.0, p);
    }

    // 18: radial motion streaks zooming from the click position
    if (u.mode == 18u) {
        let center = u.cursor;
        let k = sin(clamp(p * 1.06, 0.0, 1.0) * 3.14159265);
        var acc_a = vec4<f32>(0.0);
        var acc_b = vec4<f32>(0.0);
        for (var i = 0u; i < 8u; i = i + 1u) {
            let t = f32(i) / 7.0 - 0.5;
            let wa = (uv - center) * (1.0 + t * 0.3 * k) + center;
            let wb = (uv - center) * (1.0 - t * 0.3 * k) + center;
            acc_a = acc_a + sample_a(wa);
            acc_b = acc_b + sample_b(wb);
        }
        return mix(acc_a / 8.0, acc_b / 8.0, p);
    }

    // 19: rain: columns of B cascade down at random speeds
    if (u.mode == 19u) {
        let cols = 30.0;
        let idx = floor(uv.x * cols);
        let delay = hash(vec2<f32>(idx, 5.0)) * 0.5;
        let k = clamp((p - delay) / 0.5, 0.0, 1.0);
        let lead = k * 1.25 - 0.12; // overshoot so both ends are clean
        let wob = sin(uv.x * 47.0 + hash(vec2<f32>(idx, 9.0)) * 6.2831853) * 0.03;
        let b_amount = 1.0 - smoothstep(lead - 0.04, lead + 0.04, uv.y + wob);
        return mix(sample_a(uv), sample_b(uv), b_amount);
    }

    // fallback for unknown modes: crossfade
    return mix(sample_a(uv), sample_b(uv), p);
}