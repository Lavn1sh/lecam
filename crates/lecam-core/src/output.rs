use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotFormat {
    #[default]
    Png,
    Jpeg,
    Webp,
    Avif,
}

impl SnapshotFormat {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Avif => "avif",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Webp => "WebP",
            Self::Avif => "AVIF",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotSpec {
    pub format: SnapshotFormat,
    pub apply_effects: bool,
    pub delay_secs: u32,
    pub burst_count: u32,
    pub copy_to_clipboard: bool,
    pub output_dir: Option<PathBuf>,
}

impl Default for SnapshotSpec {
    fn default() -> Self {
        Self {
            format: SnapshotFormat::Png,
            apply_effects: true,
            delay_secs: 0,
            burst_count: 1,
            copy_to_clipboard: false,
            output_dir: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContainerFormat {
    Mkv,
    Mp4,
    Webm,
}

impl Default for ContainerFormat {
    fn default() -> Self {
        Self::default_for_host()
    }
}

impl ContainerFormat {
    /// Default recording container for the current OS:
    /// - Linux (GStreamer): crash-safe Matroska (`.mkv`).
    /// - Windows (Media Foundation) & macOS (AVAssetWriter/VideoToolbox): native `.mp4`.
    pub const fn default_for_host() -> Self {
        #[cfg(target_os = "linux")]
        {
            Self::Mkv
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::Mp4
        }
    }

    /// Whether the current OS recording backend natively writes this container format.
    pub const fn supported_on_host(self) -> bool {
        #[cfg(target_os = "linux")]
        {
            let _ = self;
            true
        }
        #[cfg(not(target_os = "linux"))]
        {
            matches!(self, Self::Mp4)
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Mkv => "mkv",
            Self::Mp4 => "mp4",
            Self::Webm => "webm",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Mkv => "Matroska (.mkv)",
            Self::Mp4 => "Fragmented MP4 (.mp4)",
            Self::Webm => "WebM (.webm)",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodecPref {
    #[default]
    Auto,
    H264,
    Hevc,
    Av1,
    Vp9,
}

impl VideoCodecPref {
    /// Whether the current OS recording backend natively encodes this video codec.
    pub const fn supported_on_host(self) -> bool {
        #[cfg(target_os = "linux")]
        {
            let _ = self;
            true
        }
        #[cfg(not(target_os = "linux"))]
        {
            matches!(self, Self::Auto | Self::H264 | Self::Hevc)
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Hardware Preferred)",
            Self::H264 => "H.264",
            Self::Hevc => "H.265 / HEVC",
            Self::Av1 => "AV1",
            Self::Vp9 => "VP9",
        }
    }
}

fn default_noise_threshold_db() -> i32 {
    -38
}

fn default_noise_highpass_hz() -> u32 {
    85
}

fn default_noise_reduction_ratio() -> u32 {
    6
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordSpec {
    pub container: ContainerFormat,
    pub codec: VideoCodecPref,
    pub bitrate_kbps: u32,
    pub include_audio: bool,
    pub audio_device: Option<String>,
    #[serde(default)]
    pub noise_filter_enabled: bool,
    #[serde(default = "default_noise_threshold_db")]
    pub noise_threshold_db: i32,
    #[serde(default = "default_noise_highpass_hz")]
    pub noise_highpass_hz: u32,
    #[serde(default = "default_noise_reduction_ratio")]
    pub noise_reduction_ratio: u32,
    #[serde(default)]
    pub vocal_compressor_enabled: bool,
    #[serde(default)]
    pub limiter_enabled: bool,
    pub output_dir: Option<PathBuf>,
    pub filename_prefix: String,
}

impl Default for RecordSpec {
    fn default() -> Self {
        Self {
            container: ContainerFormat::default_for_host(),
            codec: VideoCodecPref::Auto,
            bitrate_kbps: 6000,
            include_audio: true,
            audio_device: None,
            noise_filter_enabled: false,
            noise_threshold_db: default_noise_threshold_db(),
            noise_highpass_hz: default_noise_highpass_hz(),
            noise_reduction_ratio: default_noise_reduction_ratio(),
            vocal_compressor_enabled: false,
            limiter_enabled: false,
            output_dir: None,
            filename_prefix: "lecam".to_owned(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordingState {
    #[default]
    Idle,
    Active {
        path: PathBuf,
        elapsed_ms: u64,
        frames_written: u64,
        frames_dropped: u64,
        encoder_name: String,
        paused: bool,
    },
    Error(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcamSpec {
    pub enable_v4l2loopback: bool,
    pub loopback_device: Option<String>,
    pub enable_pipewire: bool,
    /// Native OS virtual camera output on Windows (MF/DirectShow) or macOS (Syphon/CMIO).
    #[serde(default)]
    pub enable_native_vcam: bool,
    pub output_width: Option<u32>,
    pub output_height: Option<u32>,
    pub output_fps: Option<u32>,
    pub paused: bool,
    #[serde(default)]
    pub paused_image_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcamState {
    pub loopback_active: Option<String>,
    pub pipewire_active: bool,
    #[serde(default)]
    pub native_vcam_active: bool,
    #[serde(default)]
    pub native_vcam_label: String,
    pub available_loopbacks: Vec<String>,
    pub loopback_module_installed: bool,
    pub kernel_release: String,
    pub loopback_install_hint: String,
    pub paused: bool,
    pub last_error: Option<String>,
}

impl VcamState {
    /// Returns true if any virtual camera output is currently live on the host OS.
    pub fn any_active(&self) -> bool {
        self.pipewire_active || self.loopback_active.is_some() || self.native_vcam_active
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioSourceInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PipelineStats {
    pub capture_fps: f32,
    pub output_fps: f32,
    pub dropped_frames: u64,
    pub decode_ms: f32,
    pub gpu_ms: f32,
    pub readback_ms: f32,
    pub latency_ms: f32,
    pub gpu_zero_copy: bool,
    pub audio_level_db: f32,
}
