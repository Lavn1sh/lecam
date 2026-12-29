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
    ema_mask: Vec<f32>,
    mask_u8: Vec<u8>,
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
            ema_mask: vec![0.0; px_count],
            mask_u8: vec![255; px_count],
            initialized: false,
        })
    }

    /// Runs segmentation on an incoming BGRA frame (`width × height`) and returns a temporally
    /// smoothed `SEG_W × SEG_H` (`256×144`) foreground alpha matte (`0 = background`, `255 = person`).
    pub fn infer_bgra(&mut self, bgra: &[u8], width: u32, height: u32) -> Result<&[u8]> {
        if width == 0 || height == 0 || bgra.len() < (width as usize) * (height as usize) * 4 {
            bail!("invalid BGRA buffer dimensions for segmentation");
        }

        let src_w = width as usize;
        let src_h = height as usize;
        let plane_sz = SEG_W * SEG_H;

        match self.layout {
            InputLayout::Nchw => {
                for y in 0..SEG_H {
                    let sy = (y * src_h) / SEG_H;
                    let row_off = sy * src_w * 4;
                    for x in 0..SEG_W {
                        let sx = (x * src_w) / SEG_W;
                        let off = row_off + sx * 4;
                        let b = f32::from(bgra[off]) * (1.0 / 255.0);
                        let g = f32::from(bgra[off + 1]) * (1.0 / 255.0);
                        let r = f32::from(bgra[off + 2]) * (1.0 / 255.0);
                        let idx = y * SEG_W + x;
                        self.input_buf[idx] = r;
                        self.input_buf[plane_sz + idx] = g;
                        self.input_buf[2 * plane_sz + idx] = b;
                    }
                }
            }
            InputLayout::Nhwc => {
                for y in 0..SEG_H {
                    let sy = (y * src_h) / SEG_H;
                    let row_off = sy * src_w * 4;
                    for x in 0..SEG_W {
                        let sx = (x * src_w) / SEG_W;
                        let off = row_off + sx * 4;
                        let b = f32::from(bgra[off]) * (1.0 / 255.0);
                        let g = f32::from(bgra[off + 1]) * (1.0 / 255.0);
                        let r = f32::from(bgra[off + 2]) * (1.0 / 255.0);
                        let out = (y * SEG_W + x) * 3;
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

            // Adaptive temporal EMA: calm smoothing on static edges, fast snap when subject moves
            let smoothed = if !self.initialized {
                fg_prob
            } else {
                let prev = self.ema_mask[i];
                let delta = (fg_prob - prev).abs();
                let alpha = if delta > 0.25 { 0.72 } else { 0.42 };
                prev + (fg_prob - prev) * alpha
            };
            self.ema_mask[i] = smoothed;
            self.mask_u8[i] = (smoothed.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        self.initialized = true;
        Ok(&self.mask_u8)
    }

    pub fn reset_temporal(&mut self) {
        self.initialized = false;
    }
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
