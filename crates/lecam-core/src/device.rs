use std::{fmt, path::PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DeviceId(pub String);

impl DeviceId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Produces a safe single-segment filename stem for `~/.config/lecam/devices/<stem>.toml`.
    pub fn sanitized_filename(&self) -> String {
        self.0
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for DeviceId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl From<String> for DeviceId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

/// Derives a stable `DeviceId` from udev properties when available, falling back to `bus_info`
/// or the device node path.
pub fn derive_device_id(
    vendor_id: Option<&str>,
    model_id: Option<&str>,
    serial_short: Option<&str>,
    id_path: Option<&str>,
    bus_info: &str,
    node_path: &str,
) -> DeviceId {
    if let (Some(vid), Some(pid)) = (vendor_id, model_id) {
        let vid = vid.trim();
        let pid = pid.trim();
        if !vid.is_empty() && !pid.is_empty() {
            if let Some(serial) = serial_short.map(str::trim).filter(|s| !s.is_empty()) {
                return DeviceId(format!("usb-{vid}:{pid}-{serial}"));
            }
            if let Some(path) = id_path.map(str::trim).filter(|p| !p.is_empty()) {
                return DeviceId(format!("usb-{vid}:{pid}-{path}"));
            }
            return DeviceId(format!("usb-{vid}:{pid}"));
        }
    }
    if let Some(path) = id_path.map(str::trim).filter(|p| !p.is_empty()) {
        return DeviceId(format!("path-{path}"));
    }
    let bus = bus_info.trim();
    if !bus.is_empty() {
        return DeviceId(format!("bus-{bus}"));
    }
    DeviceId(format!("node-{}", node_path.trim_start_matches('/')))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackendKind {
    V4l2,
    PipeWire,
    MediaFoundation,
    AvFoundation,
    Network,
    PhoneLink,
    VirtualSource,
    Synthetic,
}

impl fmt::Display for BackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::V4l2 => f.write_str("V4L2"),
            Self::PipeWire => f.write_str("PipeWire"),
            Self::MediaFoundation => f.write_str("Media Foundation"),
            Self::AvFoundation => f.write_str("AVFoundation"),
            Self::Network => f.write_str("Network Stream"),
            Self::PhoneLink => f.write_str("Phone Link"),
            Self::VirtualSource => f.write_str("Virtual Source"),
            Self::Synthetic => f.write_str("Synthetic"),
        }
    }
}

/// Kind of optional virtual input source (static image, looping video file, or screen/window).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VirtualSourceKind {
    ImageFile { path: PathBuf },
    VideoFile { path: PathBuf, loop_playback: bool },
    ScreenCast,
}

/// Persisted virtual input source entry (image/video file).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualSourceSpec {
    pub id: String,
    pub name: String,
    pub kind: VirtualSourceKind,
}

impl VirtualSourceSpec {
    pub fn device_id(&self) -> DeviceId {
        match self.kind {
            VirtualSourceKind::ScreenCast => DeviceId("vsrc://screencast".to_owned()),
            _ => DeviceId(format!("vsrc-{}", self.id)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkScheme {
    HttpMjpeg,
    Rtsp,
    Srt,
}

/// Persisted bookmark for a network / IP / phone camera stream (RTSP, HTTP-MJPEG, SRT).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkCameraSpec {
    pub id: String,
    pub name: String,
    pub url: String,
}

impl NetworkCameraSpec {
    pub fn device_id(&self) -> DeviceId {
        DeviceId(format!("net-{}", self.id))
    }
}

pub fn validate_network_stream_url(url: &str) -> Result<NetworkScheme, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("Enter a stream URL (http://, rtsp://, or srt://)".to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Ok(NetworkScheme::HttpMjpeg)
    } else if lower.starts_with("rtsp://") || lower.starts_with("rtsps://") {
        Ok(NetworkScheme::Rtsp)
    } else if lower.starts_with("srt://") {
        Ok(NetworkScheme::Srt)
    } else {
        Err("Unsupported scheme — use http://, https://, rtsp://, or srt://".to_owned())
    }
}

/// Live status of the on-demand zero-app QR Phone Link server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneLinkState {
    pub running: bool,
    pub lan_url: Option<String>,
    pub usb_url: Option<String>,
    pub tls_enabled: bool,
    pub port: u16,
    pub connected_clients: u32,
    pub adb_available: bool,
    pub usb_reverse_active: bool,
    pub last_error: Option<String>,
}

/// Live status of the on-demand RTMP push ingest server (for Larix Broadcaster, OBS, Moblin).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RtmpIngestState {
    pub running: bool,
    pub ingest_url: Option<String>,
    pub port: u16,
    pub connected_publishers: u32,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub path: String,
    pub name: String,
    pub driver: String,
    pub bus_info: String,
    pub driver_version: String,
    pub capabilities: Vec<String>,
    pub usb_vendor_id: Option<u16>,
    pub usb_product_id: Option<u16>,
    pub serial: Option<String>,
    pub media_node: Option<String>,
    pub backend: BackendKind,
    pub is_loopback: bool,
}
