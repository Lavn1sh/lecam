//! Concise, plain-English hover descriptions for every setting, hardware control,
//! shader effect, and parameter in LeCam.

use lecam_core::ControlGroup;

/// Returns a helpful hover description for a V4L2 hardware camera control based on its slug and group.
pub fn control_description(slug: &str, group: ControlGroup) -> &'static str {
    let s = slug.to_ascii_lowercase();
    if s.contains("auto_exposure") || s == "exposure_auto" {
        return "Choose whether the camera adjusts shutter exposure automatically or holds a manual value.";
    }
    if s.contains("exposure_dynamic_framerate") || s.contains("exposure_auto_priority") {
        return "Allows the sensor to lower frame rate in dim rooms to brighten the image. Turn off for steady FPS.";
    }
    if s.contains("exposure") {
        return "Manual sensor shutter duration. Lower values reduce motion blur; higher values brighten dim scenes.";
    }
    if s.contains("gain") {
        return "Electronic sensor amplification (ISO). Increases brightness in low light at the cost of extra grain.";
    }
    if s.contains("backlight") {
        return "Compensates for bright windows or lights behind you so your face doesn't turn into a silhouette.";
    }
    if s.contains("white_balance") && (s.contains("auto") || s.contains("automatic")) {
        return "Automatically neutralizes warm or cool room lighting. Turn off to lock a fixed Kelvin temperature.";
    }
    if s.contains("white_balance") || s.contains("temperature") {
        return "Manual color temperature in Kelvin. Lower values look cooler (blue); higher values look warmer (amber).";
    }
    if s.contains("focus") && s.contains("auto") {
        return "Continuously adjusts lens focus. Disable to lock focus at a fixed distance and stop focus hunting.";
    }
    if s.contains("focus") {
        return "Manual lens focus distance from near to infinity (available when Auto Focus is turned off).";
    }
    if s.contains("brightness") {
        return "Shifts overall black level / image brightness inside the camera ISP before effects are applied.";
    }
    if s.contains("contrast") {
        return "Adjusts tonal separation between shadows and highlights directly on the camera sensor.";
    }
    if s.contains("saturation") {
        return "Controls overall color richness on the hardware sensor. Zero produces grayscale.";
    }
    if s.contains("hue") {
        return "Rotates the hardware color wheel slightly to correct skin tone or lighting tint.";
    }
    if s.contains("gamma") {
        return "Shapes midtone brightness curve inside the camera ISP without clipping blacks or whites.";
    }
    if s.contains("sharpness") {
        return "Hardware edge enhancement. Moderate values improve clarity; too much causes halos around hair/text.";
    }
    if s.contains("power_line") {
        return "Matches your region's AC mains frequency (50 Hz or 60 Hz) to eliminate rolling bands under LED/fluorescent lights.";
    }
    if s.contains("zoom") {
        return "Optical or hardware sensor crop zoom controlled directly on the camera.";
    }
    if s.contains("pan") {
        return "Shifts the camera framing horizontally (left/right) when zoomed or motorized.";
    }
    if s.contains("tilt") {
        return "Shifts the camera framing vertically (up/down) when zoomed or motorized.";
    }
    if s.contains("privacy") {
        return "Engages the camera's hardware privacy shutter or muted output state.";
    }

    match group {
        ControlGroup::Exposure => "Adjusts camera light gathering and shutter exposure behavior.",
        ControlGroup::Focus => "Controls optical lens focus behavior on the camera hardware.",
        ControlGroup::Gain => "Controls sensor gain / ISO amplification.",
        ControlGroup::WhiteBalance => "Adjusts color balance to match your ambient lighting.",
        ControlGroup::Zoom => "Adjusts hardware zoom level.",
        ControlGroup::PanTilt => "Adjusts hardware pan/tilt framing.",
        ControlGroup::Image => "Tunes hardware image processing (tone, color, or detail).",
        ControlGroup::Power => "Anti-flicker and power-related sensor settings.",
        ControlGroup::Other => "Hardware-specific UVC/V4L2 camera parameter.",
    }
}

/// Returns a concise hover description for a shader effect node.
pub fn effect_description(effect_id: &str) -> &'static str {
    match effect_id {
        "color_grade" => {
            "Adjust exposure, contrast, saturation, white balance temperature/tint, and gamma on GPU."
        }
        "tone_curves" => {
            "Lift shadows, shape midtones, tame highlights, and apply a filmic S-curve contrast."
        }
        "lut_3d" => {
            "Apply a cinematic 3D color lookup table — choose a built-in look or load any .cube file."
        }
        "monochrome" => "Convert the video to crisp grayscale, warm sepia, or cool slate tones.",
        "sharpen" => "GPU unsharp mask to bring out crisp facial and background detail.",
        "denoise" => {
            "Edge-preserving bilateral smoothing to reduce low-light webcam grain without blurring outlines."
        }
        "blur" => "Soft Gaussian-style blur across the entire frame.",
        "vignette" => "Subtly darkens frame edges to draw attention toward the center subject.",
        "film_grain" => {
            "Adds subtle organic cinema grain to smooth out webcam compression banding."
        }
        "geometry_ptz" => {
            "Digital zoom, pan, tilt, 90° rotation, and horizontal/vertical mirror on the GPU."
        }
        "pixelate" => "Retro mosaic pixelation effect with adjustable block size.",
        "edge_detect" => "Highlights glowing outlines using a GPU Sobel edge filter.",
        "crt_scanlines" => "Retro CRT monitor look with tube curvature, scanlines, and RGB shift.",
        "chroma_key" => {
            "Green/blue screen keyer with adjustable hue, similarity, and edge feathering."
        }
        "watermark" => {
            "Places a transparent logo or badge in any corner with adjustable size and opacity."
        }
        "frame_overlay" => {
            "Composites a full-frame border, lower-third graphic, or translucent image over the entire video."
        }
        "background_matte" => {
            "On-demand AI person segmentation with optical bokeh blur, virtual background image, studio desat, or dark backdrop."
        }
        _ => "Custom user WGSL shader loaded from your shaders folder.",
    }
}

/// Returns a concise hover description for an individual effect parameter.
pub fn effect_param_description(effect_id: &str, key: &str) -> &'static str {
    match (effect_id, key) {
        ("color_grade", "exposure") => {
            "Exposure offset in photographic stops (EV). +1.0 doubles perceived brightness."
        }
        ("color_grade", "contrast") => {
            "Expands or softens the tonal gap between darks and brights around middle gray."
        }
        ("color_grade", "saturation") => {
            "Boosts or mutes color intensity. 0.0 is black-and-white; 1.0 is unchanged."
        }
        ("color_grade", "brightness") => "Linearly lifts or lowers the entire luminance range.",
        ("color_grade", "temperature") => {
            "Shifts color balance cooler (negative / blue) or warmer (positive / amber)."
        }
        ("color_grade", "tint") => {
            "Shifts green-magenta balance to fix fluorescent green casts or rosy lighting."
        }
        ("color_grade", "gamma") => {
            "Curves midtones brighter (>1.0) or deeper (<1.0) without clipping."
        }
        ("tone_curves", "shadows") => "Lifts or deepens dark areas without washing out highlights.",
        ("tone_curves", "midtones") => "Adjusts skin tones and middle brightness values.",
        ("tone_curves", "highlights") => {
            "Recovers bright areas or adds extra punch to light sources."
        }
        ("tone_curves", "s_contrast") => {
            "Blends a classic filmic S-curve for rich shadows and crisp highs."
        }
        ("lut_3d", "preset") => {
            "Pick a built-in color LUT or select Custom .cube File to load your own."
        }
        ("lut_3d", "cube_path") => "Path to a standard 3D .cube LUT file (17³–65³ supported).",
        ("lut_3d", "strength") => "How strongly the LUT blends over the original image.",
        ("monochrome", "style") => {
            "Select neutral Grayscale, Warm Sepia, or Cool Slate monochrome toning."
        }
        ("monochrome", "strength") => "Blend amount between full color (0.0) and monochrome (1.0).",
        ("sharpen", "amount") => "Strength of local edge contrast enhancement.",
        ("sharpen", "radius") => {
            "Pixel radius of the sharpening halo; smaller values keep fine texture crisp."
        }
        ("denoise", "strength") => "Overall smoothing intensity for reducing sensor noise.",
        ("denoise", "edge_threshold") => {
            "Higher values smooth across stronger contrasts; lower values protect sharp edges."
        }
        ("blur", "radius") => "Blur spread radius in pixels.",
        ("vignette", "intensity") => "How dark the corners become around the edges of the frame.",
        ("vignette", "softness") => {
            "Controls how gradually the edge darkening fades toward the center."
        }
        ("film_grain", "amount") => "Intensity of animated cinema grain texture.",
        ("geometry_ptz", "zoom") => "Digital magnification factor (1.0× = full sensor frame).",
        ("geometry_ptz", "pan") => "Horizontal framing shift when zoomed past 1.0×.",
        ("geometry_ptz", "tilt") => "Vertical framing shift when zoomed past 1.0×.",
        ("geometry_ptz", "rotate") => "Rotates the video stream in 90° increments.",
        ("geometry_ptz", "mirror_h") => "Flips the image horizontally inside the effect chain.",
        ("geometry_ptz", "flip_v") => "Flips the image vertically (useful for upside-down mounts).",
        ("pixelate", "block_size") => "Width and height of each mosaic block in pixels.",
        ("edge_detect", "strength") => "Sensitivity and brightness of detected neon edges.",
        ("edge_detect", "mix_original") => {
            "Blends the original camera image back behind the glowing edges."
        }
        ("crt_scanlines", "curvature") => "Simulates curved glass CRT tube barrel distortion.",
        ("crt_scanlines", "scanlines") => "Darkness of horizontal retro CRT scanlines.",
        ("crt_scanlines", "chroma_shift") => "Subtle red/blue channel separation near frame edges.",
        ("chroma_key", "key_hue") => "Target backdrop hue (0.33 = pure green, 0.66 = blue screen).",
        ("chroma_key", "similarity") => {
            "How closely a pixel color must match the key hue to be keyed out."
        }
        ("chroma_key", "smoothness") => {
            "Soft feathering around hair and edges to prevent harsh cutouts."
        }
        ("watermark", "image_path") => {
            "Choose a transparent PNG, WebP, or JPEG image for your corner watermark."
        }
        ("watermark", "corner") => "Which corner of the video frame anchors the watermark.",
        ("watermark", "scale") => "Watermark width as a fraction of the video frame width.",
        ("watermark", "margin") => "Inset padding between the watermark and frame edge.",
        ("watermark", "opacity") => "Transparency of the watermark (1.0 = fully opaque).",
        ("frame_overlay", "image_path") => {
            "Choose a full-frame PNG/WebP border (with transparent center) or JPEG image overlay."
        }
        ("frame_overlay", "opacity") => "Overall visibility of the full-frame overlay.",
        ("background_matte", "mode") => {
            "Choose Bokeh Blur, a custom Virtual Image, subtle Studio Desat, or a clean Dark Studio backdrop."
        }
        ("background_matte", "blur_radius") => {
            "Optical bokeh disc radius applied behind you (Soft to Strong background blur)."
        }
        ("background_matte", "bg_image_path") => {
            "Choose any PNG, JPEG, or WebP photo to place behind you in Virtual Image mode."
        }
        ("background_matte", "edge_feather") => {
            "Softness of the bilateral hair and shoulder edge transition between you and the background."
        }
        ("background_matte", "threshold") => {
            "Adjusts foreground sensitivity. Lower keeps more of you in focus; higher tightens the cutout."
        }
        _ => "Adjusts this shader parameter in real time on the GPU.",
    }
}
