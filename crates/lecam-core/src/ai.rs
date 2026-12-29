//! Platform-agnostic AI configuration and model status types for LeCam.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiModelKind {
    /// MediaPipe Selfie Segmentation Landscape (`256×144`, ~452 KB, Apache-2.0)
    SelfieSegmentation,
    /// UltraFace-RFB-320 face detector (`320×240`, ~1.3 MB, MIT)
    UltraFace320,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelDownloadState {
    #[default]
    NotDownloaded,
    Downloading,
    Ready,
    Error(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiModelsStatus {
    pub models_dir: PathBuf,
    pub selfie_seg: ModelDownloadState,
    pub ultraface: ModelDownloadState,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FramingTightness {
    Wide,
    #[default]
    Medium,
    Close,
}

impl FramingTightness {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Wide => "Wide",
            Self::Medium => "Medium",
            Self::Close => "Close",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackingSpeed {
    Calm,
    #[default]
    Balanced,
    Snappy,
}

impl TrackingSpeed {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Calm => "Calm",
            Self::Balanced => "Balanced",
            Self::Snappy => "Snappy",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct AutoFrameConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub tightness: FramingTightness,
    #[serde(default)]
    pub speed: TrackingSpeed,
    /// Vertical headroom bias (`0.0..=0.35`, default `0.12`).
    #[serde(default = "default_headroom")]
    pub headroom: f32,
}

fn default_headroom() -> f32 {
    0.12
}

impl Default for AutoFrameConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            tightness: FramingTightness::Medium,
            speed: TrackingSpeed::Balanced,
            headroom: default_headroom(),
        }
    }
}
