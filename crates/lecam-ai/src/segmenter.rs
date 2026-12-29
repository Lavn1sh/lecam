//! Pure-Rust MediaPipe Selfie Segmentation (`256×144`) runner using `tract-onnx`
//! with adaptive temporal EMA smoothing to eliminate mask flicker without ghosting.

use std::{path::Path, sync::Arc};

use anyhow::{Context, Result, bail};
use tract_onnx::{
    prelude::*,
    tract_hir::{infer::Factoid, internal::DimLike},
};

pub const SEG_W: usize = 256;
pub const SEG_H: usize = 144;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputLayout {
    Nchw, // [1, 3, H, W]
    Nhwc, // [1, H, W, 3]
}

pub struct SelfieSegmenter {
    plan: Arc<TypedRunnableModel>,
    layout: InputLayout,
    input_buf: Vec<f32>,
    raw_fg: Vec<f32>,
    ema_mask: Vec<f32>,
    mask_u8: Vec<u8>,
    last_src_dims: (u32, u32),
    initialized: bool,
}

impl SelfieSegmenter {
    pub fn load(model_path: &Path) -> Result<Self> {
        let mut raw = tract_onnx::onnx()
            .with_ignore_output_shapes(true)
            .with_ignore_value_info(true)
            .model_for_path(model_path)
            .with_context(|| format!("failed loading ONNX model {}", model_path.display()))?;

        // Detect NCHW ([1, 3, 144, 256]) vs NHWC ([1, 144, 256, 3]) from graph input fact
        let layout = detect_input_layout(&raw);
        let shape: [usize; 4] = match layout {
            InputLayout::Nchw => [1, 3, SEG_H, SEG_W],
            InputLayout::Nhwc => [1, SEG_H, SEG_W, 3],
        };
        raw.set_input_fact(0, InferenceFact::dt_shape(f32::datum_type(), shape))
            .context("failed setting Selfie Segmentation input shape")?;

        let plan = raw
            .into_optimized()
            .context("failed optimizing Selfie Segmentation ONNX graph")?
            .into_runnable()
            .context("failed building runnable Selfie Segmentation plan")?;

        let px_count = SEG_W * SEG_H;
        Ok(Self {
            plan,
            layout,
            input_buf: vec![0.0; px_count * 3],
            raw_fg: vec![0.0; px_count],
            ema_mask: vec![0.0; px_count],
            mask_u8: vec![255; px_count],
            last_src_dims: (0, 0),
            initialized: false,
        })
    }

    /// Runs segmentation on an incoming BGRA frame (`width × height`) and returns a temporally
    /// smoothed `SEG_W × SEG_H` (`256×144`) foreground alpha matte (`0 = background`, `255 = person`)
    /// aligned 1:1 with the source frame's full UV coordinates.
    ///
    /// Automatically letterboxes portrait or non-16:9 frames inside `256×144` so the CNN sees an
    /// upright, undistorted person, then bilinearly un-letterboxes the active mask region back to
    /// full-frame UV space.
    pub fn infer_bgra(&mut self, bgra: &[u8], width: u32, height: u32) -> Result<&[u8]> {
        if width == 0 || height == 0 || bgra.len() < (width as usize) * (height as usize) * 4 {
            bail!("invalid BGRA buffer dimensions for segmentation");
        }
        if self.last_src_dims != (width, height) {
            self.last_src_dims = (width, height);
            self.initialized = false;
        }

        let src_w = width as usize;
        let src_h = height as usize;
        let plane_sz = SEG_W * SEG_H;

        let lb = compute_letterbox(src_w, src_h, SEG_W, SEG_H);
        self.input_buf.fill(0.0);

        match self.layout {
            InputLayout::Nchw => {
                for y in 0..lb.inner_h {
                    let sy = ((y * src_h) / lb.inner_h).min(src_h - 1);
                    let row_off = sy * src_w * 4;
                    let dy = lb.pad_y + y;
                    for x in 0..lb.inner_w {
                        let sx = ((x * src_w) / lb.inner_w).min(src_w - 1);
                        let off = row_off + sx * 4;
                        let b = f32::from(bgra[off]) * (1.0 / 255.0);
                        let g = f32::from(bgra[off + 1]) * (1.0 / 255.0);
                        let r = f32::from(bgra[off + 2]) * (1.0 / 255.0);
                        let idx = dy * SEG_W + (lb.pad_x + x);
                        self.input_buf[idx] = r;
                        self.input_buf[plane_sz + idx] = g;
                        self.input_buf[2 * plane_sz + idx] = b;
                    }
                }
            }
            InputLayout::Nhwc => {
                for y in 0..lb.inner_h {
                    let sy = ((y * src_h) / lb.inner_h).min(src_h - 1);
                    let row_off = sy * src_w * 4;
                    let dy = lb.pad_y + y;
                    for x in 0..lb.inner_w {
                        let sx = ((x * src_w) / lb.inner_w).min(src_w - 1);
                        let off = row_off + sx * 4;
                        let b = f32::from(bgra[off]) * (1.0 / 255.0);
                        let g = f32::from(bgra[off + 1]) * (1.0 / 255.0);
                        let r = f32::from(bgra[off + 2]) * (1.0 / 255.0);
                        let out = (dy * SEG_W + (lb.pad_x + x)) * 3;
                        self.input_buf[out] = r;
                        self.input_buf[out + 1] = g;
                        self.input_buf[out + 2] = b;
                    }
                }
            }
        }

        let shape: [usize; 4] = match self.layout {
            InputLayout::Nchw => [1, 3, SEG_H, SEG_W],
            InputLayout::Nhwc => [1, SEG_H, SEG_W, 3],
        };
        let input = Tensor::from_shape(&shape, &self.input_buf)?;
        let outputs = self.plan.run(tvec!(input.into()))?;
        let out_tensor = outputs
            .first()
            .context("Selfie Segmentation returned no output tensors")?;
        let out_shape = out_tensor.shape();
        let plain = out_tensor.try_as_plain_ram()?;
        let data = plain.as_slice::<f32>()?;

        // Extract foreground probability per pixel regardless of 1-channel vs 2-channel layout
        let is_two_channel_nchw = out_shape.len() == 4
            && out_shape[1] == 2
            && out_shape[2] == SEG_H
            && out_shape[3] == SEG_W;
        let is_two_channel_nhwc = out_shape.len() == 4
            && out_shape[1] == SEG_H
            && out_shape[2] == SEG_W
            && out_shape[3] == 2;

        // Detect whether output values are raw logits (outside [0, 1]) vs already probabilities
        let mut needs_sigmoid = false;
        for &v in data.iter().step_by((data.len() / 64).max(1)) {
            if !(-0.02..=1.02).contains(&v) {
                needs_sigmoid = true;
                break;
            }
        }

        for i in 0..plane_sz {
            let fg_prob = if is_two_channel_nchw {
                let bg = data[i];
                let fg = data[plane_sz + i];
                if needs_sigmoid {
                    softmax2(bg, fg)
                } else {
                    fg.clamp(0.0, 1.0)
                }
            } else if is_two_channel_nhwc {
                let bg = data[i * 2];
                let fg = data[i * 2 + 1];
                if needs_sigmoid {
                    softmax2(bg, fg)
                } else {
                    fg.clamp(0.0, 1.0)
                }
            } else {
                let v = data[i];
                if needs_sigmoid {
                    1.0 / (1.0 + (-v).exp())
                } else {
                    v.clamp(0.0, 1.0)
                }
            };
            self.raw_fg[i] = fg_prob;
        }

        // Un-letterbox active region back into full-frame UV coordinates [0..1, 0..1]
        let is_identity =
            lb.pad_x == 0 && lb.pad_y == 0 && lb.inner_w == SEG_W && lb.inner_h == SEG_H;
        for y in 0..SEG_H {
            for x in 0..SEG_W {
                let idx = y * SEG_W + x;
                let fg_prob = if is_identity {
                    self.raw_fg[idx]
                } else {
                    let u = (x as f32 + 0.5) / (SEG_W as f32);
                    let v = (y as f32 + 0.5) / (SEG_H as f32);
                    let mx = (lb.pad_x as f32 + u * (lb.inner_w as f32) - 0.5)
                        .clamp(lb.pad_x as f32, (lb.pad_x + lb.inner_w - 1) as f32);
                    let my = (lb.pad_y as f32 + v * (lb.inner_h as f32) - 0.5)
                        .clamp(lb.pad_y as f32, (lb.pad_y + lb.inner_h - 1) as f32);
                    sample_bilinear(&self.raw_fg, SEG_W, SEG_H, mx, my)
                };

                // Adaptive temporal EMA: calm smoothing on static edges, fast snap when subject moves
                let smoothed = if !self.initialized {
                    fg_prob
                } else {
                    let prev = self.ema_mask[idx];
                    let delta = (fg_prob - prev).abs();
                    let alpha = if delta > 0.25 { 0.72 } else { 0.42 };
                    prev + (fg_prob - prev) * alpha
                };
                self.ema_mask[idx] = smoothed;
                self.mask_u8[idx] = (smoothed.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
        self.initialized = true;
        Ok(&self.mask_u8)
    }

    pub fn reset_temporal(&mut self) {
        self.initialized = false;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LetterboxRect {
    pub pad_x: usize,
    pub pad_y: usize,
    pub inner_w: usize,
    pub inner_h: usize,
}

/// Computes an aspect-preserving centered letterbox rectangle inside `(dst_w, dst_h)`.
pub(crate) fn compute_letterbox(
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> LetterboxRect {
    let sw = src_w.max(1) as f32;
    let sh = src_h.max(1) as f32;
    let dw = dst_w.max(1) as f32;
    let dh = dst_h.max(1) as f32;
    let src_ar = sw / sh;
    let dst_ar = dw / dh;
    if (src_ar - dst_ar).abs() < 0.03 {
        return LetterboxRect {
            pad_x: 0,
            pad_y: 0,
            inner_w: dst_w,
            inner_h: dst_h,
        };
    }
    let scale = (dw / sw).min(dh / sh);
    let inner_w = ((sw * scale).round() as usize).clamp(1, dst_w);
    let inner_h = ((sh * scale).round() as usize).clamp(1, dst_h);
    let pad_x = (dst_w - inner_w) / 2;
    let pad_y = (dst_h - inner_h) / 2;
    LetterboxRect {
        pad_x,
        pad_y,
        inner_w,
        inner_h,
    }
}

#[inline]
fn sample_bilinear(buf: &[f32], w: usize, h: usize, x: f32, y: f32) -> f32 {
    let x0 = (x.floor() as usize).min(w - 1);
    let y0 = (y.floor() as usize).min(h - 1);
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = (x - x0 as f32).clamp(0.0, 1.0);
    let fy = (y - y0 as f32).clamp(0.0, 1.0);
    let c00 = buf[y0 * w + x0];
    let c10 = buf[y0 * w + x1];
    let c01 = buf[y1 * w + x0];
    let c11 = buf[y1 * w + x1];
    let top = c00 + (c10 - c00) * fx;
    let bot = c01 + (c11 - c01) * fx;
    top + (bot - top) * fy
}

#[inline]
fn softmax2(bg: f32, fg: f32) -> f32 {
    let m = bg.max(fg);
    let eb = (bg - m).exp();
    let ef = (fg - m).exp();
    ef / (eb + ef).max(1e-6)
}

fn detect_input_layout(model: &InferenceModel) -> InputLayout {
    if let Ok(fact) = model.input_fact(0)
        && let Some(dims) = fact.shape.concretize()
        && dims.len() == 4
        && dims[3].to_isize().ok() == Some(3)
    {
        return InputLayout::Nhwc;
    }
    InputLayout::Nchw
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_preserves_portrait_and_landscape_aspects() {
        let land = compute_letterbox(320, 180, SEG_W, SEG_H);
        assert_eq!(
            land,
            LetterboxRect {
                pad_x: 0,
                pad_y: 0,
                inner_w: 256,
                inner_h: 144,
            }
        );

        let port = compute_letterbox(180, 320, SEG_W, SEG_H);
        assert_eq!(port.inner_h, 144);
        assert_eq!(port.inner_w, 81);
        assert_eq!(port.pad_y, 0);
        assert_eq!(port.pad_x, 87);
    }
}
