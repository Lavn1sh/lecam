//! Pure-Rust UltraFace-RFB-320 face detector (`tract-onnx`) + critically-damped spring
//! Center Stage Auto-Framing PTZ controller.

use std::{path::Path, sync::Arc, time::Instant};

use anyhow::{Context, Result, bail};
pub use lecam_core::{AutoFrameConfig, FramingTightness, TrackingSpeed};
use tract_onnx::prelude::*;

use crate::segmenter::compute_letterbox;

pub const FACE_W: usize = 320;
pub const FACE_H: usize = 240;

const fn target_face_height(tightness: FramingTightness) -> f32 {
    match tightness {
        FramingTightness::Wide => 0.21,
        FramingTightness::Medium => 0.28,
        FramingTightness::Close => 0.36,
    }
}

const fn max_zoom_for(tightness: FramingTightness) -> f32 {
    match tightness {
        FramingTightness::Wide => 1.75,
        FramingTightness::Medium => 2.20,
        FramingTightness::Close => 2.60,
    }
}

const fn spring_omega(speed: TrackingSpeed) -> f32 {
    match speed {
        TrackingSpeed::Calm => 2.2,
        TrackingSpeed::Balanced => 3.8,
        TrackingSpeed::Snappy => 6.4,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FaceBox {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub score: f32,
}

impl FaceBox {
    pub fn width(self) -> f32 {
        (self.x2 - self.x1).max(0.0)
    }

    pub fn height(self) -> f32 {
        (self.y2 - self.y1).max(0.0)
    }

    pub fn area(self) -> f32 {
        self.width() * self.height()
    }

    pub fn iou(self, other: Self) -> f32 {
        let ix1 = self.x1.max(other.x1);
        let iy1 = self.y1.max(other.y1);
        let ix2 = self.x2.min(other.x2);
        let iy2 = self.y2.min(other.y2);
        let inter = (ix2 - ix1).max(0.0) * (iy2 - iy1).max(0.0);
        let denom = self.area() + other.area() - inter;
        if denom <= 1e-6 { 0.0 } else { inter / denom }
    }
}

pub struct UltraFaceDetector {
    plan: Arc<TypedRunnableModel>,
    input_buf: Vec<f32>,
}

impl UltraFaceDetector {
    pub fn load(model_path: &Path) -> Result<Self> {
        let plan = tract_onnx::onnx()
            .with_ignore_output_shapes(true)
            .with_ignore_value_info(true)
            .model_for_path(model_path)
            .with_context(|| format!("failed loading UltraFace ONNX {}", model_path.display()))?
            .with_input_fact(
                0,
                InferenceFact::dt_shape(f32::datum_type(), [1, 3, FACE_H, FACE_W]),
            )
            .context("failed setting UltraFace input shape")?
            .into_optimized()
            .context("failed optimizing UltraFace ONNX graph")?
            .into_runnable()
            .context("failed building runnable UltraFace plan")?;

        Ok(Self {
            plan,
            input_buf: vec![0.0; 3 * FACE_H * FACE_W],
        })
    }

    /// Detects faces in an incoming BGRA frame (`width × height`), returning NMS-filtered
    /// normalized bounding boxes sorted by confidence descending.
    pub fn detect_bgra(&mut self, bgra: &[u8], width: u32, height: u32) -> Result<Vec<FaceBox>> {
        if width == 0 || height == 0 || bgra.len() < (width as usize) * (height as usize) * 4 {
            bail!("invalid BGRA buffer dimensions for face detection");
        }

        let src_w = width as usize;
        let src_h = height as usize;
        let plane_sz = FACE_W * FACE_H;
        const INV_128: f32 = 1.0 / 128.0;

        // Aspect-preserving letterbox into 320×240 so portrait phone faces are never squished
        let lb = compute_letterbox(src_w, src_h, FACE_W, FACE_H);
        self.input_buf.fill(0.0);

        for y in 0..lb.inner_h {
            let sy = ((y * src_h) / lb.inner_h).min(src_h - 1);
            let row_off = sy * src_w * 4;
            let dy = lb.pad_y + y;
            for x in 0..lb.inner_w {
                let sx = ((x * src_w) / lb.inner_w).min(src_w - 1);
                let off = row_off + sx * 4;
                let b = (f32::from(bgra[off]) - 127.0) * INV_128;
                let g = (f32::from(bgra[off + 1]) - 127.0) * INV_128;
                let r = (f32::from(bgra[off + 2]) - 127.0) * INV_128;
                let idx = dy * FACE_W + (lb.pad_x + x);
                self.input_buf[idx] = r;
                self.input_buf[plane_sz + idx] = g;
                self.input_buf[2 * plane_sz + idx] = b;
            }
        }

        let input = Tensor::from_shape(&[1, 3, FACE_H, FACE_W], &self.input_buf)?;
        let outputs = self.plan.run(tvec!(input.into()))?;
        if outputs.len() < 2 {
            bail!("UltraFace returned fewer than 2 output tensors");
        }

        // UltraFace outputs: [1, N, 2] scores and [1, N, 4] boxes (detect order robustly by last dim)
        let (scores_t, boxes_t) = if outputs[0].shape().last().copied() == Some(2) {
            (&outputs[0], &outputs[1])
        } else {
            (&outputs[1], &outputs[0])
        };

        let scores_plain = scores_t.try_as_plain_ram()?;
        let boxes_plain = boxes_t.try_as_plain_ram()?;
        let scores = scores_plain.as_slice::<f32>()?;
        let boxes = boxes_plain.as_slice::<f32>()?;
        let count = (scores.len() / 2).min(boxes.len() / 4);

        let x_off = (lb.pad_x as f32) / (FACE_W as f32);
        let y_off = (lb.pad_y as f32) / (FACE_H as f32);
        let x_span = ((lb.inner_w as f32) / (FACE_W as f32)).max(1e-4);
        let y_span = ((lb.inner_h as f32) / (FACE_H as f32)).max(1e-4);

        let mut candidates: Vec<FaceBox> = Vec::new();
        for i in 0..count {
            let face_score = scores[i * 2 + 1];
            if face_score < 0.68 {
                continue;
            }
            // Map box coordinates cleanly from letterboxed 320×240 space back to full source UV [0, 1]
            let x1 = ((boxes[i * 4] - x_off) / x_span).clamp(0.0, 1.0);
            let y1 = ((boxes[i * 4 + 1] - y_off) / y_span).clamp(0.0, 1.0);
            let x2 = ((boxes[i * 4 + 2] - x_off) / x_span).clamp(0.0, 1.0);
            let y2 = ((boxes[i * 4 + 3] - y_off) / y_span).clamp(0.0, 1.0);
            if x2 - x1 > 0.03 && y2 - y1 > 0.03 {
                candidates.push(FaceBox {
                    x1,
                    y1,
                    x2,
                    y2,
                    score: face_score,
                });
            }
        }

        candidates.sort_by(|a, b| b.score.total_cmp(&a.score));

        let mut kept: Vec<FaceBox> = Vec::with_capacity(4);
        for cand in candidates {
            if kept.iter().all(|k| k.iou(cand) < 0.35) {
                kept.push(cand);
                if kept.len() >= 6 {
                    break;
                }
            }
        }
        Ok(kept)
    }
}

#[derive(Clone, Copy, Debug)]
struct Spring1D {
    pos: f32,
    vel: f32,
}

impl Spring1D {
    const fn new(pos: f32) -> Self {
        Self { pos, vel: 0.0 }
    }

    /// Analytic critically-damped spring update (unconditionally stable for any `dt > 0`).
    fn step(&mut self, target: f32, omega: f32, dt: f32) -> f32 {
        let dt = dt.clamp(0.001, 0.1);
        let x = self.pos - target;
        let exp = (-omega * dt).exp();
        let next_x = (x + (self.vel + omega * x) * dt) * exp;
        let next_vel = (self.vel - (self.vel + omega * x) * omega * dt) * exp;
        self.pos = target + next_x;
        self.vel = next_vel;
        self.pos
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoFrameOutput {
    pub zoom: f32,
    pub pan: f32,
    pub tilt: f32,
    pub faces_detected: u32,
}

impl Default for AutoFrameOutput {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: 0.0,
            tilt: 0.0,
            faces_detected: 0,
        }
    }
}

/// Critically-damped spring tracker driving LeCam's GPU Digital PTZ (`zoom`, `pan`, `tilt`).
/// Handles single-person framing, automatic multi-person group framing, deadzone stabilization,
/// and graceful recentering when the subject steps out of view.
pub struct AutoFrameTracker {
    zoom: Spring1D,
    pan: Spring1D,
    tilt: Spring1D,
    target_zoom: f32,
    target_pan: f32,
    target_tilt: f32,
    faces_detected: u32,
    last_face_at: Option<Instant>,
    last_step_at: Instant,
}

impl Default for AutoFrameTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoFrameTracker {
    pub fn new() -> Self {
        Self {
            zoom: Spring1D::new(1.0),
            pan: Spring1D::new(0.0),
            tilt: Spring1D::new(0.0),
            target_zoom: 1.0,
            target_pan: 0.0,
            target_tilt: 0.0,
            faces_detected: 0,
            last_face_at: None,
            last_step_at: Instant::now(),
        }
    }

    pub fn reset(&mut self) {
        self.zoom = Spring1D::new(1.0);
        self.pan = Spring1D::new(0.0);
        self.tilt = Spring1D::new(0.0);
        self.target_zoom = 1.0;
        self.target_pan = 0.0;
        self.target_tilt = 0.0;
        self.faces_detected = 0;
        self.last_face_at = None;
        self.last_step_at = Instant::now();
    }

    /// Updates target framing from freshly detected face boxes (called at 10–15 Hz).
    pub fn observe_faces(&mut self, faces: &[FaceBox], cfg: AutoFrameConfig) {
        self.faces_detected = faces.len() as u32;
        if faces.is_empty() {
            return;
        }
        self.last_face_at = Some(Instant::now());

        // Compute union box across all detected faces (naturally handles solo & group framing!)
        let mut x1 = 1.0f32;
        let mut y1 = 1.0f32;
        let mut x2 = 0.0f32;
        let mut y2 = 0.0f32;
        for f in faces {
            x1 = x1.min(f.x1);
            y1 = y1.min(f.y1);
            x2 = x2.max(f.x2);
            y2 = y2.max(f.y2);
        }

        let box_w = (x2 - x1).max(0.04);
        let box_h = (y2 - y1).max(0.04);
        let cx = (x1 + x2) * 0.5;
        let cy = (y1 + y2) * 0.5;

        // Compute zoom so face(s) fill the desired framing tightness without clipping group edges
        let zoom_by_h = target_face_height(cfg.tightness) / box_h;
        let zoom_by_w = if faces.len() > 1 {
            0.62 / box_w
        } else {
            0.46 / box_w
        };
        let desired_zoom = zoom_by_h
            .min(zoom_by_w)
            .clamp(1.0, max_zoom_for(cfg.tightness));

        // Convert desired center into LeCam's PTZ normalized pan/tilt [-1, 1]
        // In WGSL: center = 0.5 + pan * max_shift, where max_shift = (1 - 1/zoom) * 0.5
        let headroom_offset = cfg.headroom.clamp(0.0, 0.35) * (1.0 / desired_zoom);
        let desired_cy = (cy + headroom_offset * 0.55).clamp(0.0, 1.0);
        let max_shift = ((1.0 - 1.0 / desired_zoom) * 0.5).max(1e-4);

        let (desired_pan, desired_tilt) = if desired_zoom <= 1.03 {
            (0.0, 0.0)
        } else {
            (
                ((cx - 0.5) / max_shift).clamp(-1.0, 1.0),
                ((desired_cy - 0.5) / max_shift).clamp(-1.0, 1.0),
            )
        };

        // Deadzone prevents micro head movements from causing distracting camera drift
        const DEADZONE_POS: f32 = 0.045;
        const DEADZONE_ZOOM: f32 = 0.05;
        if (desired_zoom - self.target_zoom).abs() > DEADZONE_ZOOM {
            self.target_zoom = desired_zoom;
        }
        if (desired_pan - self.target_pan).abs() > DEADZONE_POS {
            self.target_pan = desired_pan;
        }
        if (desired_tilt - self.target_tilt).abs() > DEADZONE_POS {
            self.target_tilt = desired_tilt;
        }
    }

    /// Advances the spring animation smoothly at preview frame cadence (30–60 FPS).
    pub fn step(&mut self, cfg: AutoFrameConfig) -> AutoFrameOutput {
        let now = Instant::now();
        let dt = now.duration_since(self.last_step_at).as_secs_f32();
        self.last_step_at = now;
        self.step_with_dt(cfg, dt)
    }

    pub fn step_with_dt(&mut self, cfg: AutoFrameConfig, dt: f32) -> AutoFrameOutput {
        // If no face seen for > 2.2s, gently recenter to full wide frame
        if self.faces_detected == 0
            && self
                .last_face_at
                .is_none_or(|t| t.elapsed().as_secs_f32() > 2.2)
        {
            self.target_zoom = 1.0;
            self.target_pan = 0.0;
            self.target_tilt = 0.0;
        }

        let omega = spring_omega(cfg.speed);
        let zoom = self
            .zoom
            .step(self.target_zoom, omega * 0.85, dt)
            .clamp(1.0, 3.0);
        let pan = self.pan.step(self.target_pan, omega, dt).clamp(-1.0, 1.0);
        let tilt = self.tilt.step(self.target_tilt, omega, dt).clamp(-1.0, 1.0);

        AutoFrameOutput {
            zoom,
            pan,
            tilt,
            faces_detected: self.faces_detected,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_tracker_smoothly_frames_off_center_face_and_recenters() {
        let mut tracker = AutoFrameTracker::new();
        let cfg = AutoFrameConfig {
            enabled: true,
            tightness: FramingTightness::Medium,
            speed: TrackingSpeed::Balanced,
            headroom: 0.12,
        };
        // Face on right side of frame, fairly small (15% height)
        let face = FaceBox {
            x1: 0.68,
            y1: 0.35,
            x2: 0.80,
            y2: 0.50,
            score: 0.95,
        };
        tracker.observe_faces(&[face], cfg);

        let mut out = AutoFrameOutput::default();
        for _ in 0..90 {
            out = tracker.step_with_dt(cfg, 1.0 / 30.0);
        }
        assert!(
            out.zoom > 1.4,
            "expected zoom-in on distant face, got {}",
            out.zoom
        );
        assert!(
            out.pan > 0.3,
            "expected rightward pan toward x=0.74, got {}",
            out.pan
        );
        assert_eq!(out.faces_detected, 1);

        // Group framing widens zoom automatically when a second person appears on the left
        let face_left = FaceBox {
            x1: 0.15,
            y1: 0.35,
            x2: 0.27,
            y2: 0.50,
            score: 0.92,
        };
        let solo_zoom = out.zoom;
        tracker.observe_faces(&[face, face_left], cfg);
        for _ in 0..90 {
            out = tracker.step_with_dt(cfg, 1.0 / 30.0);
        }
        assert!(
            out.zoom < solo_zoom,
            "group framing should widen zoom ({} < {})",
            out.zoom,
            solo_zoom
        );
        assert!(
            out.pan.abs() < 0.25,
            "group framing should recenter between faces, got pan {}",
            out.pan
        );
    }
}
