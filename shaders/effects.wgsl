struct EffectUniforms {
    kind: u32,
    width: f32,
    height: f32,
    time: f32,
    p0: vec4<f32>,
    p1: vec4<f32>,
};

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var input_tex: texture_2d<f32>;
@group(0) @binding(1) var lut_tex: texture_3d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;
@group(0) @binding(3) var<uniform> u: EffectUniforms;
@group(0) @binding(4) var overlay_tex: texture_2d<f32>;
@group(0) @binding(5) var mask_tex: texture_2d<f32>;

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

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn hash12(p: vec2<f32>) -> f32 {
    var p3 = fract(vec3<f32>(p.xyx) * 0.1031);
    p3 = p3 + dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}

fn rgb_to_hsv(c: vec3<f32>) -> vec3<f32> {
    let k = vec4<f32>(0.0, -1.0 / 3.0, 2.0 / 3.0, -1.0);
    let p = mix(vec4<f32>(c.bg, k.wz), vec4<f32>(c.gb, k.xy), step(c.b, c.g));
    let q = mix(vec4<f32>(p.xyw, c.r), vec4<f32>(c.r, p.yzx), step(p.x, c.r));
    let d = q.x - min(q.w, q.y);
    let e = 1.0e-10;
    return vec3<f32>(abs(q.z + (q.w - q.y) / (6.0 * d + e)), d / (q.x + e), q.x);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let texel = vec2<f32>(1.0 / max(u.width, 1.0), 1.0 / max(u.height, 1.0));
    let uv = clamp(in.uv, vec2<f32>(0.0), vec2<f32>(1.0));

    switch (u.kind) {
        // 1: Colour Grade (p0: exposure_ev, contrast, saturation, brightness; p1: temperature, tint, gamma, _)
        case 1u: {
            var c = textureSampleLevel(input_tex, linear_sampler, uv, 0.0).rgb;
            c = c * exp2(u.p0.x);
            c = c + vec3<f32>(u.p0.w);
            c = (c - 0.5) * u.p0.y + 0.5;
            let y = luma(c);
            c = mix(vec3<f32>(y), c, u.p0.z);
            // Temperature & tint
            c.r = c.r + u.p1.x * 0.15;
            c.b = c.b - u.p1.x * 0.15;
            c.g = c.g + u.p1.y * 0.12;
            c = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
            let inv_gamma = 1.0 / max(u.p1.z, 0.1);
            c = pow(c, vec3<f32>(inv_gamma));
            return vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
        }
        // 2: Tone Curves (p0: shadows, midtones, highlights, s_contrast)
        case 2u: {
            var c = textureSampleLevel(input_tex, linear_sampler, uv, 0.0).rgb;
            let sh_mask = vec3<f32>(1.0) - smoothstep(vec3<f32>(0.0), vec3<f32>(0.5), c);
            let hi_mask = smoothstep(vec3<f32>(0.5), vec3<f32>(1.0), c);
            c = c + sh_mask * u.p0.x * 0.25 + hi_mask * u.p0.z * 0.25;
            c = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
            c = pow(c, vec3<f32>(1.0 / max(1.0 + u.p0.y * 0.5, 0.2)));
            let sc = smoothstep(vec3<f32>(0.0), vec3<f32>(1.0), c);
            c = mix(c, sc, clamp(u.p0.w, 0.0, 1.0));
            return vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
        }
        // 3: 3D LUT (p0.x = strength, p0.y = lut_size)
        case 3u: {
            let base = textureSampleLevel(input_tex, linear_sampler, uv, 0.0).rgb;
            let sz = max(u.p0.y, 2.0);
            let scale = (sz - 1.0) / sz;
            let offset = 0.5 / sz;
            let lut_uv = clamp(base, vec3<f32>(0.0), vec3<f32>(1.0)) * scale + offset;
            let graded = textureSampleLevel(lut_tex, linear_sampler, lut_uv, 0.0).rgb;
            return vec4<f32>(mix(base, graded, clamp(u.p0.x, 0.0, 1.0)), 1.0);
        }
        // 4: Monochrome / Sepia (p0.x = mode 0=grayscale 1=sepia 2=cool, p0.y = strength)
        case 4u: {
            let base = textureSampleLevel(input_tex, linear_sampler, uv, 0.0).rgb;
            let y = luma(base);
            var toned = vec3<f32>(y);
            if (u.p0.x > 0.5 && u.p0.x < 1.5) {
                toned = vec3<f32>(y * 1.12, y * 0.96, y * 0.78);
            } else if (u.p0.x >= 1.5) {
                toned = vec3<f32>(y * 0.85, y * 0.98, y * 1.14);
            }
            return vec4<f32>(clamp(mix(base, toned, clamp(u.p0.y, 0.0, 1.0)), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
        }
        // 5: Sharpen / Unsharp Mask (p0.x = amount, p0.y = radius)
        case 5u: {
            let r = max(u.p0.y, 0.5);
            let c = textureSampleLevel(input_tex, linear_sampler, uv, 0.0).rgb;
            let n = textureSampleLevel(input_tex, linear_sampler, uv + vec2<f32>(0.0, -r) * texel, 0.0).rgb;
            let s = textureSampleLevel(input_tex, linear_sampler, uv + vec2<f32>(0.0,  r) * texel, 0.0).rgb;
            let e = textureSampleLevel(input_tex, linear_sampler, uv + vec2<f32>( r, 0.0) * texel, 0.0).rgb;
            let w = textureSampleLevel(input_tex, linear_sampler, uv + vec2<f32>(-r, 0.0) * texel, 0.0).rgb;
            let blur = (n + s + e + w) * 0.25;
            let sharp = c + (c - blur) * u.p0.x;
            return vec4<f32>(clamp(sharp, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
        }
        // 6: Bilateral Denoise (p0.x = strength, p0.y = edge_threshold)
        case 6u: {
            let center = textureSampleLevel(input_tex, linear_sampler, uv, 0.0).rgb;
            let sigma_r = max(u.p0.y, 0.02);
            var sum = vec3<f32>(0.0);
            var wsum = 0.0;
            for (var dy = -2; dy <= 2; dy = dy + 1) {
                for (var dx = -2; dx <= 2; dx = dx + 1) {
                    let s_uv = clamp(uv + vec2<f32>(f32(dx), f32(dy)) * texel, vec2<f32>(0.0), vec2<f32>(1.0));
                    let sample_c = textureSampleLevel(input_tex, linear_sampler, s_uv, 0.0).rgb;
                    let spatial = exp(-f32(dx * dx + dy * dy) / 4.5);
                    let diff = sample_c - center;
                    let range_w = exp(-dot(diff, diff) / (2.0 * sigma_r * sigma_r));
                    let w = spatial * range_w;
                    sum = sum + sample_c * w;
                    wsum = wsum + w;
                }
            }
            let filtered = sum / max(wsum, 1e-5);
            return vec4<f32>(mix(center, filtered, clamp(u.p0.x, 0.0, 1.0)), 1.0);
        }
        // 7: Blur (p0.x = radius)
        case 7u: {
            let rad = max(u.p0.x, 0.0);
            var sum = vec3<f32>(0.0);
            var wsum = 0.0;
            for (var dy = -3; dy <= 3; dy = dy + 1) {
                for (var dx = -3; dx <= 3; dx = dx + 1) {
                    let offset = vec2<f32>(f32(dx), f32(dy)) * (rad * 0.5) * texel;
                    let w = exp(-f32(dx * dx + dy * dy) / 6.0);
                    sum = sum + textureSampleLevel(input_tex, linear_sampler, clamp(uv + offset, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb * w;
                    wsum = wsum + w;
                }
            }
            return vec4<f32>(sum / max(wsum, 1e-5), 1.0);
        }
        // 8: Vignette (p0.x = intensity, p0.y = softness)
        case 8u: {
            let c = textureSampleLevel(input_tex, linear_sampler, uv, 0.0).rgb;
            let d = length(uv - vec2<f32>(0.5, 0.5)) * 1.4142;
            let vig = 1.0 - smoothstep(1.0 - clamp(u.p0.y, 0.05, 0.95), 1.05, d) * clamp(u.p0.x, 0.0, 1.0);
            return vec4<f32>(c * vig, 1.0);
        }
        // 9: Film Grain (p0.x = amount)
        case 9u: {
            let c = textureSampleLevel(input_tex, linear_sampler, uv, 0.0).rgb;
            let n = hash12(uv * vec2<f32>(u.width, u.height) + fract(u.time) * 97.13) - 0.5;
            return vec4<f32>(clamp(c + vec3<f32>(n * u.p0.x * 0.25), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
        }
        // 10: Geometry / Software PTZ (p0.x = zoom >= 1.0, p0.y = pan -1..1, p0.z = tilt -1..1, p0.w = rotate_quadrants; p1.x = mirror_h, p1.y = flip_v)
        case 10u: {
            var q = uv;
            if (u.p1.x > 0.5) { q.x = 1.0 - q.x; }
            if (u.p1.y > 0.5) { q.y = 1.0 - q.y; }
            let rot = u32(round(u.p0.w)) % 4u;
            if (rot == 1u) {
                q = vec2<f32>(q.y, 1.0 - q.x);
            } else if (rot == 2u) {
                q = vec2<f32>(1.0 - q.x, 1.0 - q.y);
            } else if (rot == 3u) {
                q = vec2<f32>(1.0 - q.y, q.x);
            }
            let zoom = max(u.p0.x, 1.0);
            let max_shift = (1.0 - 1.0 / zoom) * 0.5;
            let center = vec2<f32>(0.5 + clamp(u.p0.y, -1.0, 1.0) * max_shift, 0.5 + clamp(u.p0.z, -1.0, 1.0) * max_shift);
            let zoomed_uv = clamp((q - vec2<f32>(0.5)) / zoom + center, vec2<f32>(0.0), vec2<f32>(1.0));
            return vec4<f32>(textureSampleLevel(input_tex, linear_sampler, zoomed_uv, 0.0).rgb, 1.0);
        }
        // 11: Pixelate (p0.x = block_size_px)
        case 11u: {
            let bsize = max(u.p0.x, 2.0);
            let grid = vec2<f32>(max(u.width / bsize, 1.0), max(u.height / bsize, 1.0));
            let p_uv = (floor(uv * grid) + 0.5) / grid;
            return vec4<f32>(textureSampleLevel(input_tex, linear_sampler, clamp(p_uv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb, 1.0);
        }
        // 12: Edge Detect (p0.x = strength, p0.y = mix_original)
        case 12u: {
            let tl = luma(textureSampleLevel(input_tex, linear_sampler, uv + vec2<f32>(-1.0, -1.0) * texel, 0.0).rgb);
            let tc = luma(textureSampleLevel(input_tex, linear_sampler, uv + vec2<f32>( 0.0, -1.0) * texel, 0.0).rgb);
            let tr = luma(textureSampleLevel(input_tex, linear_sampler, uv + vec2<f32>( 1.0, -1.0) * texel, 0.0).rgb);
            let ml = luma(textureSampleLevel(input_tex, linear_sampler, uv + vec2<f32>(-1.0,  0.0) * texel, 0.0).rgb);
            let mr = luma(textureSampleLevel(input_tex, linear_sampler, uv + vec2<f32>( 1.0,  0.0) * texel, 0.0).rgb);
            let bl = luma(textureSampleLevel(input_tex, linear_sampler, uv + vec2<f32>(-1.0,  1.0) * texel, 0.0).rgb);
            let bc = luma(textureSampleLevel(input_tex, linear_sampler, uv + vec2<f32>( 0.0,  1.0) * texel, 0.0).rgb);
            let br = luma(textureSampleLevel(input_tex, linear_sampler, uv + vec2<f32>( 1.0,  1.0) * texel, 0.0).rgb);
            let gx = -tl - 2.0 * ml - bl + tr + 2.0 * mr + br;
            let gy = -tl - 2.0 * tc - tr + bl + 2.0 * bc + br;
            let edge = clamp(sqrt(gx * gx + gy * gy) * u.p0.x, 0.0, 1.0);
            let orig = textureSampleLevel(input_tex, linear_sampler, uv, 0.0).rgb;
            let edge_col = vec3<f32>(edge * 0.4, edge * 0.95, edge);
            return vec4<f32>(mix(edge_col, orig + edge_col * 0.6, clamp(u.p0.y, 0.0, 1.0)), 1.0);
        }
        // 13: CRT / Scanlines (p0.x = curvature, p0.y = scanline_strength, p0.z = chroma_shift)
        case 13u: {
            var q = uv * 2.0 - 1.0;
            let r2 = dot(q, q);
            q = q * (1.0 + u.p0.x * 0.18 * r2);
            let cuv = q * 0.5 + 0.5;
            if (cuv.x < 0.0 || cuv.x > 1.0 || cuv.y < 0.0 || cuv.y > 1.0) {
                return vec4<f32>(0.02, 0.02, 0.03, 1.0);
            }
            let shift = u.p0.z * 0.004;
            let r = textureSampleLevel(input_tex, linear_sampler, clamp(cuv + vec2<f32>(shift, 0.0), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).r;
            let g = textureSampleLevel(input_tex, linear_sampler, cuv, 0.0).g;
            let b = textureSampleLevel(input_tex, linear_sampler, clamp(cuv - vec2<f32>(shift, 0.0), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).b;
            let scan = 1.0 - u.p0.y * 0.35 * (0.5 + 0.5 * sin(cuv.y * u.height * 3.14159265));
            return vec4<f32>(vec3<f32>(r, g, b) * scan, 1.0);
        }
        // 14: Chroma Key (p0.x = key_hue 0..1, p0.y = similarity, p0.z = smoothness)
        case 14u: {
            let c = textureSampleLevel(input_tex, linear_sampler, uv, 0.0).rgb;
            let hsv = rgb_to_hsv(c);
            let dh = min(abs(hsv.x - u.p0.x), 1.0 - abs(hsv.x - u.p0.x));
            let dist = sqrt(dh * dh * 4.0 + pow(max(0.4 - hsv.y, 0.0), 2.0));
            let mask = smoothstep(u.p0.y, u.p0.y + max(u.p0.z, 0.02), dist);
            let bg = vec3<f32>(0.09, 0.11, 0.16);
            return vec4<f32>(mix(bg, c, mask), 1.0);
        }
        // 15: Image / Watermark / Frame Overlay
        // p0: (mode 0=corner 1=full_frame, corner 0=BR 1=BL 2=TR 3=TL, scale, margin)
        // p1: (opacity, overlay_aspect, frame_aspect, has_overlay)
        case 15u: {
            let base = textureSampleLevel(input_tex, linear_sampler, uv, 0.0).rgb;
            if (u.p1.w < 0.5) {
                return vec4<f32>(base, 1.0);
            }
            let opacity = clamp(u.p1.x, 0.0, 1.0);
            if (u.p0.x >= 0.5) {
                let ov = textureSampleLevel(overlay_tex, linear_sampler, uv, 0.0);
                let a = clamp(ov.a * opacity, 0.0, 1.0);
                return vec4<f32>(mix(base, ov.rgb, a), 1.0);
            }
            let scale = clamp(u.p0.z, 0.04, 1.0);
            let margin = clamp(u.p0.w, 0.0, 0.25);
            let ov_ar = max(u.p1.y, 0.1);
            let fr_ar = max(u.p1.z, 0.1);
            let box_w = scale;
            let box_h = clamp(box_w * (fr_ar / ov_ar), 0.02, 1.0);
            let corner = u32(round(u.p0.y)) % 4u;
            var x0 = 1.0 - margin - box_w;
            var y0 = 1.0 - margin - box_h;
            if (corner == 1u) {
                x0 = margin;
                y0 = 1.0 - margin - box_h;
            } else if (corner == 2u) {
                x0 = 1.0 - margin - box_w;
                y0 = margin;
            } else if (corner == 3u) {
                x0 = margin;
                y0 = margin;
            }
            let local_uv = (uv - vec2<f32>(x0, y0)) / vec2<f32>(max(box_w, 0.001), max(box_h, 0.001));
            if (local_uv.x >= 0.0 && local_uv.x <= 1.0 && local_uv.y >= 0.0 && local_uv.y <= 1.0) {
                let ov = textureSampleLevel(overlay_tex, linear_sampler, local_uv, 0.0);
                let a = clamp(ov.a * opacity, 0.0, 1.0);
                return vec4<f32>(mix(base, ov.rgb, a), 1.0);
            }
            return vec4<f32>(base, 1.0);
        }
        // 16: AI Background Blur / Virtual Background Matte
        // p0: (mode 0=bokeh 1=image 2=studio_desat 3=studio_backdrop, blur_radius, edge_feather, threshold)
        // p1: (has_mask, has_bg_image, bg_aspect, frame_aspect)
        case 16u: {
            let fg = textureSampleLevel(input_tex, linear_sampler, uv, 0.0).rgb;
            if (u.p1.x < 0.5) {
                return vec4<f32>(fg, 1.0);
            }

            // Joint bilateral edge refinement: snaps 256x144 segmentation matte onto crisp
            // full-resolution hair/shoulder color boundaries in a single fragment pass.
            let m_texel = vec2<f32>(1.0 / 256.0, 1.0 / 144.0);
            let sigma_c = 0.16;
            var m_sum = 0.0;
            var w_sum = 0.0;
            for (var dy = -2; dy <= 2; dy = dy + 1) {
                for (var dx = -2; dx <= 2; dx = dx + 1) {
                    let off = vec2<f32>(f32(dx), f32(dy)) * m_texel;
                    let s_uv = clamp(uv + off, vec2<f32>(0.0), vec2<f32>(1.0));
                    let s_col = textureSampleLevel(input_tex, linear_sampler, s_uv, 0.0).rgb;
                    let s_m = textureSampleLevel(mask_tex, linear_sampler, s_uv, 0.0).r;
                    let diff = s_col - fg;
                    let spatial_w = exp(-f32(dx * dx + dy * dy) / 4.5);
                    let color_w = exp(-dot(diff, diff) / (2.0 * sigma_c * sigma_c));
                    let w = spatial_w * color_w;
                    m_sum = m_sum + s_m * w;
                    w_sum = w_sum + w;
                }
            }
            let refined = m_sum / max(w_sum, 1e-5);
            let thresh = clamp(u.p0.w, 0.2, 0.8);
            let feather = clamp(u.p0.z, 0.03, 0.45);
            let alpha = smoothstep(thresh - feather * 0.5, thresh + feather * 0.5, refined);

            let mode = u32(round(u.p0.x));
            var bg = fg;
            if (mode == 0u) {
                // Smooth multi-ring bokeh blur (background only)
                let rad = max(u.p0.y, 1.0);
                var b_sum = vec3<f32>(0.0);
                var b_w = 0.0;
                // 16-tap golden-angle spiral disc kernel for creamy optical bokeh
                for (var i = 0; i < 16; i = i + 1) {
                    let fi = f32(i) + 0.5;
                    let r = sqrt(fi / 16.0) * rad;
                    let ang = fi * 2.39996323;
                    let sample_uv = clamp(
                        uv + vec2<f32>(cos(ang), sin(ang)) * r * texel,
                        vec2<f32>(0.0),
                        vec2<f32>(1.0),
                    );
                    let s_c = textureSampleLevel(input_tex, linear_sampler, sample_uv, 0.0).rgb;
                    let s_m = textureSampleLevel(mask_tex, linear_sampler, sample_uv, 0.0).r;
                    // Down-weight foreground bleed into background blur halo
                    let bg_w = mix(1.0, 0.15, smoothstep(0.45, 0.85, s_m));
                    b_sum = b_sum + s_c * bg_w;
                    b_w = b_w + bg_w;
                }
                bg = b_sum / max(b_w, 1e-4);
            } else if (mode == 1u && u.p1.y >= 0.5) {
                // Cover-cropped custom virtual background image
                let bg_ar = max(u.p1.z, 0.1);
                let fr_ar = max(u.p1.w, 0.1);
                var bg_uv = uv;
                if (bg_ar > fr_ar) {
                    let scale_x = fr_ar / bg_ar;
                    bg_uv.x = (uv.x - 0.5) * scale_x + 0.5;
                } else {
                    let scale_y = bg_ar / fr_ar;
                    bg_uv.y = (uv.y - 0.5) * scale_y + 0.5;
                }
                bg = textureSampleLevel(overlay_tex, linear_sampler, clamp(bg_uv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
            } else if (mode == 2u) {
                // Studio Desat & Soft Dim: keeps room context subtle & calm
                let rad = max(u.p0.y * 0.45, 1.0);
                var b_sum = vec3<f32>(0.0);
                for (var i = 0; i < 8; i = i + 1) {
                    let fi = f32(i) + 0.5;
                    let ang = fi * 2.39996323;
                    let sample_uv = clamp(
                        uv + vec2<f32>(cos(ang), sin(ang)) * rad * texel,
                        vec2<f32>(0.0),
                        vec2<f32>(1.0),
                    );
                    b_sum = b_sum + textureSampleLevel(input_tex, linear_sampler, sample_uv, 0.0).rgb;
                }
                let soft = b_sum * 0.125;
                let y = luma(soft);
                bg = mix(vec3<f32>(y), soft, 0.25) * 0.62;
            } else {
                // Warm dark studio backdrop gradient
                let d = length((uv - vec2<f32>(0.5, 0.42)) * vec2<f32>(1.3, 1.0));
                let center_col = vec3<f32>(0.15, 0.13, 0.10);
                let edge_col = vec3<f32>(0.04, 0.04, 0.04);
                bg = mix(center_col, edge_col, clamp(d, 0.0, 1.0));
            }

            return vec4<f32>(mix(bg, fg, alpha), 1.0);
        }
        default: {
            return textureSampleLevel(input_tex, linear_sampler, uv, 0.0);
        }
    }
}
