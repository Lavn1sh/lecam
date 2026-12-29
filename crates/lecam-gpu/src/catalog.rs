use lecam_core::{EffectCategory, EffectMeta, ParamDesc, ParamKind};

fn float_param(key: &str, label: &str, min: f32, max: f32, step: f32, default: f32) -> ParamDesc {
    ParamDesc {
        key: key.to_owned(),
        label: label.to_owned(),
        kind: ParamKind::Float {
            min,
            max,
            step,
            default,
        },
    }
}

fn bool_param(key: &str, label: &str, default: bool) -> ParamDesc {
    ParamDesc {
        key: key.to_owned(),
        label: label.to_owned(),
        kind: ParamKind::Bool { default },
    }
}

fn choice_param(key: &str, label: &str, options: &[&str], default: usize) -> ParamDesc {
    ParamDesc {
        key: key.to_owned(),
        label: label.to_owned(),
        kind: ParamKind::Choice {
            options: options.iter().map(|s| (*s).to_owned()).collect(),
            default,
        },
    }
}

pub fn builtin_effects_catalog() -> Vec<EffectMeta> {
    vec![
        EffectMeta {
            id: "color_grade".to_owned(),
            name: "Colour Grade".to_owned(),
            category: EffectCategory::Color,
            params: vec![
                float_param("exposure", "Exposure (EV)", -2.0, 2.0, 0.05, 0.0),
                float_param("contrast", "Contrast", 0.5, 2.0, 0.02, 1.0),
                float_param("saturation", "Saturation", 0.0, 2.0, 0.02, 1.0),
                float_param("brightness", "Brightness", -0.5, 0.5, 0.01, 0.0),
                float_param("temperature", "Temperature", -1.0, 1.0, 0.02, 0.0),
                float_param("tint", "Tint", -1.0, 1.0, 0.02, 0.0),
                float_param("gamma", "Gamma", 0.5, 2.2, 0.02, 1.0),
            ],
            compile_error: None,
        },
        EffectMeta {
            id: "tone_curves".to_owned(),
            name: "Tone Curves".to_owned(),
            category: EffectCategory::Color,
            params: vec![
                float_param("shadows", "Shadow Lift", -1.0, 1.0, 0.02, 0.0),
                float_param("midtones", "Midtones", -1.0, 1.0, 0.02, 0.0),
                float_param("highlights", "Highlight Gain", -1.0, 1.0, 0.02, 0.0),
                float_param("s_contrast", "S-Curve", 0.0, 1.0, 0.02, 0.25),
            ],
            compile_error: None,
        },
        EffectMeta {
            id: "lut_3d".to_owned(),
            name: "3D LUT (.cube)".to_owned(),
            category: EffectCategory::Color,
            params: vec![
                choice_param(
                    "preset",
                    "LUT Preset",
                    &["Teal & Orange", "Warm Film", "Custom .cube File"],
                    0,
                ),
                ParamDesc {
                    key: "cube_path".to_owned(),
                    label: "Custom .cube Path".to_owned(),
                    kind: ParamKind::Path {
                        extension: "cube".to_owned(),
                    },
                },
                float_param("strength", "Intensity", 0.0, 1.0, 0.02, 0.85),
            ],
            compile_error: None,
        },
        EffectMeta {
            id: "monochrome".to_owned(),
            name: "Monochrome & Sepia".to_owned(),
            category: EffectCategory::Color,
            params: vec![
                choice_param(
                    "style",
                    "Tone",
                    &["Grayscale", "Warm Sepia", "Cool Slate"],
                    0,
                ),
                float_param("strength", "Blend", 0.0, 1.0, 0.02, 1.0),
            ],
            compile_error: None,
        },
        EffectMeta {
            id: "sharpen".to_owned(),
            name: "Sharpen (Unsharp)".to_owned(),
            category: EffectCategory::Detail,
            params: vec![
                float_param("amount", "Amount", 0.0, 2.5, 0.05, 0.8),
                float_param("radius", "Radius (px)", 0.5, 3.0, 0.1, 1.0),
            ],
            compile_error: None,
        },
        EffectMeta {
            id: "denoise".to_owned(),
            name: "Bilateral Denoise".to_owned(),
            category: EffectCategory::Detail,
            params: vec![
                float_param("strength", "Strength", 0.0, 1.0, 0.02, 0.65),
                float_param(
                    "edge_threshold",
                    "Edge Preservation",
                    0.03,
                    0.35,
                    0.01,
                    0.10,
                ),
            ],
            compile_error: None,
        },
        EffectMeta {
            id: "blur".to_owned(),
            name: "Soft Blur".to_owned(),
            category: EffectCategory::Detail,
            params: vec![float_param("radius", "Radius", 0.0, 6.0, 0.1, 2.0)],
            compile_error: None,
        },
        EffectMeta {
            id: "vignette".to_owned(),
            name: "Optical Vignette".to_owned(),
            category: EffectCategory::Detail,
            params: vec![
                float_param("intensity", "Intensity", 0.0, 1.0, 0.02, 0.45),
                float_param("softness", "Feather", 0.1, 0.9, 0.02, 0.55),
            ],
            compile_error: None,
        },
        EffectMeta {
            id: "film_grain".to_owned(),
            name: "Film Grain".to_owned(),
            category: EffectCategory::Detail,
            params: vec![float_param("amount", "Amount", 0.0, 1.0, 0.02, 0.25)],
            compile_error: None,
        },
        EffectMeta {
            id: "geometry_ptz".to_owned(),
            name: "Digital Zoom, Pan & Rotate".to_owned(),
            category: EffectCategory::Geometry,
            params: vec![
                float_param("zoom", "Zoom", 1.0, 4.0, 0.05, 1.0),
                float_param("pan", "Pan", -1.0, 1.0, 0.02, 0.0),
                float_param("tilt", "Tilt", -1.0, 1.0, 0.02, 0.0),
                choice_param("rotate", "Rotate", &["0°", "90°", "180°", "270°"], 0),
                bool_param("mirror_h", "Mirror Horizontal", false),
                bool_param("flip_v", "Flip Vertical", false),
            ],
            compile_error: None,
        },
        EffectMeta {
            id: "pixelate".to_owned(),
            name: "Pixelate / Mosaic".to_owned(),
            category: EffectCategory::Fun,
            params: vec![float_param(
                "block_size",
                "Block Size (px)",
                2.0,
                48.0,
                1.0,
                10.0,
            )],
            compile_error: None,
        },
        EffectMeta {
            id: "edge_detect".to_owned(),
            name: "Neon Edge Detect".to_owned(),
            category: EffectCategory::Fun,
            params: vec![
                float_param("strength", "Edge Gain", 0.5, 5.0, 0.1, 2.0),
                float_param("mix_original", "Original Blend", 0.0, 1.0, 0.02, 0.2),
            ],
            compile_error: None,
        },
        EffectMeta {
            id: "crt_scanlines".to_owned(),
            name: "CRT & Scanlines".to_owned(),
            category: EffectCategory::Fun,
            params: vec![
                float_param("curvature", "Tube Curvature", 0.0, 1.0, 0.02, 0.35),
                float_param("scanlines", "Scanline Depth", 0.0, 1.0, 0.02, 0.55),
                float_param("chroma_shift", "RGB Aberration", 0.0, 2.0, 0.05, 0.6),
            ],
            compile_error: None,
        },
        EffectMeta {
            id: "chroma_key".to_owned(),
            name: "Chroma Key".to_owned(),
            category: EffectCategory::Fun,
            params: vec![
                float_param("key_hue", "Key Hue (0.33=Green)", 0.0, 1.0, 0.01, 0.33),
                float_param("similarity", "Similarity", 0.05, 0.6, 0.01, 0.22),
                float_param("smoothness", "Edge Smoothness", 0.02, 0.3, 0.01, 0.08),
            ],
            compile_error: None,
        },
        EffectMeta {
            id: "watermark".to_owned(),
            name: "Corner Watermark".to_owned(),
            category: EffectCategory::Geometry,
            params: vec![
                ParamDesc {
                    key: "image_path".to_owned(),
                    label: "Logo / Watermark Image".to_owned(),
                    kind: ParamKind::Path {
                        extension: "png".to_owned(),
                    },
                },
                choice_param(
                    "corner",
                    "Corner",
                    &["Bottom-right", "Bottom-left", "Top-right", "Top-left"],
                    0,
                ),
                float_param("scale", "Size", 0.05, 0.75, 0.01, 0.20),
                float_param("margin", "Margin", 0.0, 0.15, 0.005, 0.03),
                float_param("opacity", "Opacity", 0.0, 1.0, 0.02, 0.90),
            ],
            compile_error: None,
        },
        EffectMeta {
            id: "frame_overlay".to_owned(),
            name: "Frame / Border Overlay".to_owned(),
            category: EffectCategory::Geometry,
            params: vec![
                ParamDesc {
                    key: "image_path".to_owned(),
                    label: "Frame / Overlay Image".to_owned(),
                    kind: ParamKind::Path {
                        extension: "png".to_owned(),
                    },
                },
                float_param("opacity", "Opacity", 0.0, 1.0, 0.02, 1.0),
            ],
            compile_error: None,
        },
        EffectMeta {
            id: "background_matte".to_owned(),
            name: "AI Background Blur & Matte".to_owned(),
            category: EffectCategory::Detail,
            params: vec![
                choice_param(
                    "mode",
                    "Background Style",
                    &["Bokeh Blur", "Virtual Image", "Studio Desat", "Dark Studio"],
                    0,
                ),
                float_param("blur_radius", "Blur Strength", 2.0, 16.0, 0.5, 8.0),
                ParamDesc {
                    key: "bg_image_path".to_owned(),
                    label: "Virtual Background Image".to_owned(),
                    kind: ParamKind::Path {
                        extension: "png".to_owned(),
                    },
                },
                float_param("edge_feather", "Edge Feather", 0.05, 0.45, 0.02, 0.20),
                float_param("threshold", "Cutout Threshold", 0.25, 0.75, 0.02, 0.50),
            ],
            compile_error: None,
        },
    ]
}
