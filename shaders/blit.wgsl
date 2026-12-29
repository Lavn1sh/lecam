struct BlitParams {
    mirror_horizontal: u32,
    split_compare: u32,
    split_pos: f32,
    swap_rb: u32,
    uv_scale_x: f32,
    uv_scale_y: f32,
    zebra_enabled: u32,
    time_s: f32,
};

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var processed_tex: texture_2d<f32>;
@group(0) @binding(1) var raw_tex: texture_2d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;
@group(0) @binding(3) var<uniform> params: BlitParams;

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

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let sx = select(params.uv_scale_x, 1.0, params.uv_scale_x <= 0.0);
    let sy = select(params.uv_scale_y, 1.0, params.uv_scale_y <= 0.0);
    var sample_uv = (clamp(in.uv, vec2<f32>(0.0), vec2<f32>(1.0)) - vec2<f32>(0.5)) * vec2<f32>(sx, sy) + vec2<f32>(0.5);
    sample_uv = clamp(sample_uv, vec2<f32>(0.0), vec2<f32>(1.0));
    if (params.mirror_horizontal != 0u) {
        sample_uv.x = 1.0 - sample_uv.x;
    }

    var color = textureSampleLevel(processed_tex, linear_sampler, sample_uv, 0.0).rgb;
    if (params.split_compare != 0u) {
        if (in.uv.x < params.split_pos) {
            color = textureSampleLevel(raw_tex, linear_sampler, sample_uv, 0.0).rgb;
        }
        if (abs(in.uv.x - params.split_pos) < 0.002) {
            color = vec3<f32>(0.914, 0.757, 0.424);
        }
    }

    if (params.zebra_enabled != 0u) {
        let y = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
        if (y > 0.94) {
            let stripe = floor((in.pos.x + in.pos.y + params.time_s * 42.0) / 6.0);
            if (stripe - floor(stripe * 0.5) * 2.0 < 0.5) {
                color = mix(color, vec3<f32>(0.914, 0.757, 0.424), 0.75);
            } else {
                color = color * 0.32;
            }
        }
    }

    if (params.swap_rb != 0u) {
        color = color.bgr;
    }
    return vec4<f32>(color, 1.0);
}
