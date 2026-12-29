//! Decoupled async AI worker thread using a 1-slot latest-wins mailbox.
//!
//! Never blocks camera capture or GPU preview rendering; spawns lazily only when at least
//! one AI feature is active, and exits cleanly when disabled.

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossbeam_channel::{Sender, bounded};
use parking_lot::Mutex;

use crate::{
    auto_frame::{FaceBox, UltraFaceDetector},
    models::{AiModelKind, model_path},
    segmenter::{SEG_H, SEG_W, SelfieSegmenter},
};

#[derive(Clone)]
pub struct SegmentationMatte {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
    pub seq: u64,
}

#[derive(Clone, Debug)]
pub struct FaceDetectionResult {
    pub faces: Vec<FaceBox>,
    pub seq: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AiWorkerDemand {
    pub run_segmentation: bool,
    pub run_face_tracking: bool,
}

struct MailboxFrame {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    seq: u64,
}

struct SharedState {
    demand: Mutex<AiWorkerDemand>,
    pending_frame: Mutex<Option<MailboxFrame>>,
    latest_matte: Mutex<Option<Arc<SegmentationMatte>>>,
    latest_faces: Mutex<Option<Arc<FaceDetectionResult>>>,
    last_error: Mutex<Option<String>>,
    last_seg_ms: AtomicU64,
    last_face_ms: AtomicU64,
    stop: AtomicBool,
}

/// Handle to the lazily-spawned background AI inference worker.
pub struct AiWorkerHandle {
    shared: Arc<SharedState>,
    wake_tx: Sender<()>,
    join: Option<JoinHandle<()>>,
}

impl AiWorkerHandle {
    pub fn spawn(models_dir: PathBuf, initial_demand: AiWorkerDemand) -> anyhow::Result<Self> {
        let shared = Arc::new(SharedState {
            demand: Mutex::new(initial_demand),
            pending_frame: Mutex::new(None),
            latest_matte: Mutex::new(None),
            latest_faces: Mutex::new(None),
            last_error: Mutex::new(None),
            last_seg_ms: AtomicU64::new(0),
            last_face_ms: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        });
        let (wake_tx, wake_rx) = bounded::<()>(1);
        let st = Arc::clone(&shared);

        let join = thread::Builder::new()
            .name("lecam-ai-worker".to_owned())
            .spawn(move || {
                let mut segmenter: Option<SelfieSegmenter> = None;
                let mut face_detector: Option<UltraFaceDetector> = None;
                let mut last_face_run = Instant::now() - Duration::from_secs(1);

                loop {
                    if st.stop.load(Ordering::Acquire) {
                        break;
                    }
                    let _ = wake_rx.recv_timeout(Duration::from_millis(80));
                    if st.stop.load(Ordering::Acquire) {
                        break;
                    }

                    let demand = *st.demand.lock();
                    if !demand.run_segmentation {
                        segmenter = None;
                    }
                    if !demand.run_face_tracking {
                        face_detector = None;
                    }
                    if !demand.run_segmentation && !demand.run_face_tracking {
                        continue;
                    }

                    let Some(frame) = st.pending_frame.lock().take() else {
                        continue;
                    };

                    // 1. Selfie Segmentation (runs at full available throughput, ~20–30 Hz)
                    if demand.run_segmentation {
                        if segmenter.is_none() {
                            let path = model_path(&models_dir, AiModelKind::SelfieSegmentation);
                            if path.is_file() {
                                match SelfieSegmenter::load(&path) {
                                    Ok(s) => {
                                        tracing::info!("Loaded Selfie Segmentation ONNX model");
                                        segmenter = Some(s);
                                    }
                                    Err(err) => {
                                        *st.last_error.lock() =
                                            Some(format!("Selfie Segmentation load error: {err}"));
                                    }
                                }
                            }
                        }
                        if let Some(seg) = segmenter.as_mut() {
                            let t0 = Instant::now();
                            match seg.infer_bgra(&frame.bgra, frame.width, frame.height) {
                                Ok(mask) => {
                                    let ms = (t0.elapsed().as_secs_f32() * 1000.0).round() as u64;
                                    st.last_seg_ms.store(ms, Ordering::Relaxed);
                                    *st.latest_matte.lock() = Some(Arc::new(SegmentationMatte {
                                        width: SEG_W as u32,
                                        height: SEG_H as u32,
                                        data: mask.to_vec(),
                                        seq: frame.seq,
                                    }));
                                }
                                Err(err) => {
                                    *st.last_error.lock() =
                                        Some(format!("Segmentation error: {err}"));
                                }
                            }
                        }
                    }

                    // 2. UltraFace Face Detection (throttled to ~12 Hz; spring animates at 30–60 FPS)
                    if demand.run_face_tracking
                        && last_face_run.elapsed() >= Duration::from_millis(80)
                    {
                        last_face_run = Instant::now();
                        if face_detector.is_none() {
                            let path = model_path(&models_dir, AiModelKind::UltraFace320);
                            if path.is_file() {
                                match UltraFaceDetector::load(&path) {
                                    Ok(d) => {
                                        tracing::info!("Loaded UltraFace-RFB-320 ONNX model");
                                        face_detector = Some(d);
                                    }
                                    Err(err) => {
                                        *st.last_error.lock() =
                                            Some(format!("UltraFace load error: {err}"));
                                    }
                                }
                            }
                        }
                        if let Some(det) = face_detector.as_mut() {
                            let t0 = Instant::now();
                            match det.detect_bgra(&frame.bgra, frame.width, frame.height) {
                                Ok(faces) => {
                                    let ms = (t0.elapsed().as_secs_f32() * 1000.0).round() as u64;
                                    st.last_face_ms.store(ms, Ordering::Relaxed);
                                    *st.latest_faces.lock() = Some(Arc::new(FaceDetectionResult {
                                        faces,
                                        seq: frame.seq,
                                    }));
                                }
                                Err(err) => {
                                    *st.last_error.lock() =
                                        Some(format!("Face detection error: {err}"));
                                }
                            }
                        }
                    }
                }
            })?;

        Ok(Self {
            shared,
            wake_tx,
            join: Some(join),
        })
    }

    pub fn set_demand(&self, demand: AiWorkerDemand) {
        *self.shared.demand.lock() = demand;
        let _ = self.wake_tx.try_send(());
    }

    /// Drops the latest downscaled BGRA frame into the 1-slot mailbox without ever blocking.
    pub fn submit_frame(&self, width: u32, height: u32, bgra: Vec<u8>, seq: u64) {
        *self.shared.pending_frame.lock() = Some(MailboxFrame {
            width,
            height,
            bgra,
            seq,
        });
        let _ = self.wake_tx.try_send(());
    }

    pub fn latest_matte(&self) -> Option<Arc<SegmentationMatte>> {
        self.shared.latest_matte.lock().clone()
    }

    pub fn take_latest_faces(&self) -> Option<Arc<FaceDetectionResult>> {
        self.shared.latest_faces.lock().take()
    }

    pub fn take_error(&self) -> Option<String> {
        self.shared.last_error.lock().take()
    }

    pub fn last_seg_ms(&self) -> u64 {
        self.shared.last_seg_ms.load(Ordering::Relaxed)
    }

    pub fn last_face_ms(&self) -> u64 {
        self.shared.last_face_ms.load(Ordering::Relaxed)
    }
}

impl Drop for AiWorkerHandle {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        let _ = self.wake_tx.try_send(());
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}
