struct ConvertParams {
    format_kind: u32,
    width: u32,
    height: u32,
    color_matrix: u32, // 0 = BT.601, 1 = BT.709
    full_range: u32,   // 0 = Limited, 1 = Full
    sw_brightness: f32,
    sw_wb_temp_k: f32,
    _pad: u32,
};

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var plane0: texture_2d<f32>;
@group(0) @binding(1) var plane1: texture_2d<f32>;
@group(0) @binding(2) var plane2: texture_2d<f32>;
@group(0) @binding(3) var linear_sampler: sampler;
@group(0) @binding(4) var<uniform> params: ConvertParams;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VsOut {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 3.0,  1.0),
    );
    let p = pos[vi];
    var out: VsOut;
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>((p.x + 1.0) * 0.5, (1.0 - p.y) * 0.5);
    return out;
}

fn yuv_to_rgb(y_raw: f32, u_raw: f32, v_raw: f32) -> vec3<f32> {
    var y: f32;
    var u: f32;
    var v: f32;
    if (params.full_range != 0u) {
        y = y_raw;
        u = u_raw - 0.5;
        v = v_raw - 0.5;
    } else {
        y = (y_raw - (16.0 / 255.0)) * (255.0 / 219.0);
        u = (u_raw - 0.5) * (255.0 / 224.0);
        v = (v_raw - 0.5) * (255.0 / 224.0);
    }

    var rgb: vec3<f32>;
    if (params.color_matrix == 1u) {
        // BT.709
        rgb = vec3<f32>(
            y + 1.5748 * v,
            y - 0.1873 * u - 0.4681 * v,
            y + 1.8556 * u,
        );
    } else {
        // BT.601
        rgb = vec3<f32>(
            y + 1.4020 * v,
            y - 0.344136 * u - 0.714136 * v,
            y + 1.7720 * u,
        );
    }
    return clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn apply_sw_fallbacks(rgb_in: vec3<f32>) -> vec3<f32> {
    var c = rgb_in + vec3<f32>(params.sw_brightness);
    // Neutral WB is 6500K; warm < 6500 boosts blue to compensate or shifts warmth intuitively
    let wb_shift = (params.sw_wb_temp_k - 6500.0) / 4000.0;
    c.r = c.r * (1.0 + 0.18 * wb_shift);
    c.b = c.b * (1.0 - 0.18 * wb_shift);
    return clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let uv = clamp(in.uv, vec2<f32>(0.0), vec2<f32>(1.0));
    var rgb = vec3<f32>(0.0);

    switch (params.format_kind) {
        // 0 = RGBA8
        case 0u: {
            rgb = textureSampleLevel(plane0, linear_sampler, uv, 0.0).rgb;
        }
        // 1 = BGRA8 (uploaded as Rgba8Unorm raw bytes B,G,R,A)
        case 1u: {
            let s = textureSampleLevel(plane0, linear_sampler, uv, 0.0);
            rgb = s.bgr;
        }
        // 2 = YUYV, 3 = UYVY (uploaded as Rgba8Unorm of width/2)
        case 2u, 3u: {
            let px = min(u32(uv.x * f32(params.width)), params.width - 1u);
            let py = min(u32(uv.y * f32(params.height)), params.height - 1u);
            let macro_w = max(params.width / 2u, 1u);
            let mx = min(px / 2u, macro_w - 1u);
            let m = textureLoad(plane0, vec2<i32>(i32(mx), i32(py)), 0);
            let odd = (px & 1u) == 1u;
            var y: f32;
            var u: f32;
            var v: f32;
            if (params.format_kind == 2u) {
                y = select(m.r, m.b, odd);
                u = m.g;
                v = m.a;
            } else {
                y = select(m.g, m.a, odd);
                u = m.r;
                v = m.b;
            }
            rgb = yuv_to_rgb(y, u, v);
        }
        // 4 = NV12 (plane0 = R8 Y, plane1 = RG8 UV)
        case 4u: {
            let y = textureSampleLevel(plane0, linear_sampler, uv, 0.0).r;
            let uv_s = textureSampleLevel(plane1, linear_sampler, uv, 0.0).rg;
            rgb = yuv_to_rgb(y, uv_s.r, uv_s.g);
        }
        // 5 = I420 / YU12 (plane0 = Y, plane1 = U, plane2 = V)
        case 5u: {
            let y = textureSampleLevel(plane0, linear_sampler, uv, 0.0).r;
            let u = textureSampleLevel(plane1, linear_sampler, uv, 0.0).r;
            let v = textureSampleLevel(plane2, linear_sampler, uv, 0.0).r;
            rgb = yuv_to_rgb(y, u, v);
        }
        // 6 = YV12 (plane0 = Y, plane1 = V, plane2 = U)
        case 6u: {
            let y = textureSampleLevel(plane0, linear_sampler, uv, 0.0).r;
            let v = textureSampleLevel(plane1, linear_sampler, uv, 0.0).r;
            let u = textureSampleLevel(plane2, linear_sampler, uv, 0.0).r;
            rgb = yuv_to_rgb(y, u, v);
        }
        // 7 = GREY (R8)
        default: {
            let y = textureSampleLevel(plane0, linear_sampler, uv, 0.0).r;
            rgb = vec3<f32>(y);
        }
    }

    return vec4<f32>(apply_sw_fallbacks(rgb), 1.0);
}
