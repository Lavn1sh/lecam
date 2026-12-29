//! Optional pure-Rust on-demand AI workers for LeCam (Selfie Segmentation & Smart Auto-Framing).
//!
//! Zero threads, zero RAM, and zero GPU overhead until the user explicitly enables an AI feature.

pub mod auto_frame;
pub mod models;
pub mod segmenter;
pub mod worker;

pub use auto_frame::{
    AutoFrameConfig, AutoFrameOutput, AutoFrameTracker, FACE_H, FACE_W, FaceBox, FramingTightness,
    TrackingSpeed, UltraFaceDetector,
};
pub use models::{
    AiModelKind, AiModelSpec, AiModelsStatus, ModelDownloadState, SELFIE_SEG_SPEC, ULTRAFACE_SPEC,
    compute_file_sha256, delete_cached_model, download_and_verify_model, model_path, model_spec,
    scan_models_status, verify_model_file,
};
pub use segmenter::{SEG_H, SEG_W, SelfieSegmenter};
pub use worker::{AiWorkerDemand, AiWorkerHandle, FaceDetectionResult, SegmentationMatte};

#[cfg(test)]
mod tests {
    use std::{path::Path, time::Instant};

    use super::*;

    #[test]
    fn probe_downloaded_onnx_models_if_present() {
        let seg_path = Path::new("/tmp/lecam-model-probe/selfie_seg.onnx");
        if seg_path.is_file() {
            assert!(
                verify_model_file(seg_path, AiModelKind::SelfieSegmentation)
                    .expect("verify selfie hash")
            );
            let t_load = Instant::now();
            let mut seg = SelfieSegmenter::load(seg_path).expect("load selfie segmentation");
            println!(
                "SelfieSegmenter loaded in {:.1} ms",
                t_load.elapsed().as_secs_f32() * 1000.0
            );
            let frame = vec![128u8; 320 * 180 * 4];
            let mut total_ms = 0.0f32;
            for _ in 0..3 {
                let t0 = Instant::now();
                let mask = seg.infer_bgra(&frame, 320, 180).expect("infer selfie");
                total_ms += t0.elapsed().as_secs_f32() * 1000.0;
                assert_eq!(mask.len(), SEG_W * SEG_H);
            }
            println!("SelfieSegmenter avg (debug): {:.1} ms", total_ms / 3.0);
        }

        let face_path = Path::new("/tmp/lecam-model-probe/ultraface_320.onnx");
        if face_path.is_file() {
            assert!(
                verify_model_file(face_path, AiModelKind::UltraFace320)
                    .expect("verify ultraface hash")
            );
            let t_load = Instant::now();
            let mut det = UltraFaceDetector::load(face_path).expect("load ultraface");
            println!(
                "UltraFaceDetector loaded in {:.1} ms",
                t_load.elapsed().as_secs_f32() * 1000.0
            );
            let frame = vec![128u8; 320 * 240 * 4];
            let t0 = Instant::now();
            let faces = det.detect_bgra(&frame, 320, 240).expect("infer ultraface");
            println!(
                "UltraFaceDetector run (debug): {:.1} ms, faces={}",
                t0.elapsed().as_secs_f32() * 1000.0,
                faces.len()
            );
        }
    }
}
