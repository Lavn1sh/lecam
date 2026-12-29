//! On-demand AI model catalog, SHA-256 verification, and atomic local cache management
//! (`~/.local/share/lecam/models/`). Models are never bundled in the LeCam binary.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail};
pub use lecam_core::{AiModelKind, AiModelsStatus, ModelDownloadState};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug)]
pub struct AiModelSpec {
    pub kind: AiModelKind,
    pub id: &'static str,
    pub display_name: &'static str,
    pub filename: &'static str,
    pub download_url: &'static str,
    pub sha256: &'static str,
    pub approx_size_kb: u32,
    pub license: &'static str,
}

pub const SELFIE_SEG_SPEC: AiModelSpec = AiModelSpec {
    kind: AiModelKind::SelfieSegmentation,
    id: "selfie_segmentation",
    display_name: "Selfie Segmentation (256×144)",
    filename: "selfie_segmentation_landscape_256x144.onnx",
    download_url: "https://huggingface.co/onnx-community/mediapipe_selfie_segmentation_landscape/resolve/main/onnx/model.onnx",
    sha256: "7a0adcfdb1715d3b0ff0f61486d8a181c33f4a208343a5abfccbc6540e872d24",
    approx_size_kb: 452,
    license: "Apache-2.0",
};

pub const ULTRAFACE_SPEC: AiModelSpec = AiModelSpec {
    kind: AiModelKind::UltraFace320,
    id: "ultraface_320",
    display_name: "UltraFace Face Tracker (320×240)",
    filename: "ultraface_rfb_320.onnx",
    download_url: "https://raw.githubusercontent.com/Linzaer/Ultra-Light-Fast-Generic-Face-Detector-1MB/master/models/onnx/version-RFB-320.onnx",
    sha256: "34cd7e60aeff28744c657de7a3dc64e872d506741de66987f3426f2b79f88017",
    approx_size_kb: 1270,
    license: "MIT",
};

pub const fn model_spec(kind: AiModelKind) -> &'static AiModelSpec {
    match kind {
        AiModelKind::SelfieSegmentation => &SELFIE_SEG_SPEC,
        AiModelKind::UltraFace320 => &ULTRAFACE_SPEC,
    }
}

pub fn scan_models_status(models_dir: PathBuf) -> AiModelsStatus {
    let selfie_ready = model_path(&models_dir, AiModelKind::SelfieSegmentation).is_file();
    let face_ready = model_path(&models_dir, AiModelKind::UltraFace320).is_file();
    AiModelsStatus {
        models_dir,
        selfie_seg: if selfie_ready {
            ModelDownloadState::Ready
        } else {
            ModelDownloadState::NotDownloaded
        },
        ultraface: if face_ready {
            ModelDownloadState::Ready
        } else {
            ModelDownloadState::NotDownloaded
        },
    }
}

pub fn model_path(models_dir: &Path, kind: AiModelKind) -> PathBuf {
    models_dir.join(model_spec(kind).filename)
}

/// Computes the lowercase hex SHA-256 digest of a file on disk.
pub fn compute_file_sha256(path: &Path) -> Result<String> {
    let mut file =
        fs::File::open(path).with_context(|| format!("failed opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

/// Verifies an existing local model matches its pinned SHA-256 checksum.
pub fn verify_model_file(path: &Path, kind: AiModelKind) -> Result<bool> {
    if !path.is_file() {
        return Ok(false);
    }
    let actual = compute_file_sha256(path)?;
    Ok(actual.eq_ignore_ascii_case(model_spec(kind).sha256))
}

/// Downloads an ONNX model on demand into `models_dir`, verifies its pinned SHA-256 hash,
/// and atomically moves it into place. Never leaves a corrupt or half-downloaded file behind.
pub fn download_and_verify_model(models_dir: &Path, kind: AiModelKind) -> Result<PathBuf> {
    let spec = model_spec(kind);
    fs::create_dir_all(models_dir)
        .with_context(|| format!("failed creating models directory {}", models_dir.display()))?;

    let final_path = model_path(models_dir, kind);
    if verify_model_file(&final_path, kind).unwrap_or(false) {
        return Ok(final_path);
    }

    let tmp_path = models_dir.join(format!("{}.download.tmp", spec.filename));
    let _ = fs::remove_file(&tmp_path);

    tracing::info!(
        "Downloading {} ({} KB) from {}",
        spec.display_name,
        spec.approx_size_kb,
        spec.download_url
    );

    let output = Command::new("curl")
        .args([
            "-fsSL",
            "--connect-timeout",
            "15",
            "--max-time",
            "120",
            "--retry",
            "2",
            "-o",
        ])
        .arg(&tmp_path)
        .arg(spec.download_url)
        .output()
        .context("failed spawning `curl` to download AI model")?;

    if !output.status.success() {
        let _ = fs::remove_file(&tmp_path);
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "Download failed for {}: {}",
            spec.display_name,
            stderr.trim()
        );
    }

    let actual_hash = compute_file_sha256(&tmp_path)?;
    if !actual_hash.eq_ignore_ascii_case(spec.sha256) {
        let _ = fs::remove_file(&tmp_path);
        bail!(
            "SHA-256 mismatch for {}: expected {}, got {}",
            spec.display_name,
            spec.sha256,
            actual_hash
        );
    }

    fs::rename(&tmp_path, &final_path)
        .with_context(|| format!("failed moving verified model into {}", final_path.display()))?;

    tracing::info!(
        "Verified and cached {} at {}",
        spec.display_name,
        final_path.display()
    );
    Ok(final_path)
}

/// Removes a cached ONNX model from disk (frees local storage cleanly).
pub fn delete_cached_model(models_dir: &Path, kind: AiModelKind) -> Result<()> {
    let path = model_path(models_dir, kind);
    if path.exists() {
        fs::remove_file(&path).with_context(|| format!("failed removing {}", path.display()))?;
    }
    Ok(())
}
