use std::fmt;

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
    Synthetic,
}

impl fmt::Display for BackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::V4l2 => f.write_str("V4L2"),
            Self::PipeWire => f.write_str("PipeWire"),
            Self::Synthetic => f.write_str("Synthetic"),
        }
    }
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
