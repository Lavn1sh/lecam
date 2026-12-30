//! Camera capture backends and hotplug monitoring for LeCam.

#[cfg(target_os = "macos")]
pub mod avfoundation;
#[cfg(target_os = "windows")]
pub mod media_foundation;
pub mod network;
pub mod phone_link;
#[cfg(target_os = "linux")]
pub mod pipewire;
pub mod qr;
pub mod rtmp_ingest;
mod self_signed_cert;
pub mod sources;
pub mod synthetic;
#[cfg(target_os = "linux")]
pub mod v4l2;
#[cfg(target_os = "linux")]
pub mod v4l2_sys;

use std::{
    sync::{Arc, OnceLock},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::Result;
#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
use anyhow::bail;
use crossbeam_channel::Receiver;
use lecam_core::{
    ControlDesc, ControlFlags, DeviceId, DeviceInfo, FormatCaps, Frame, FrameFormat,
    NetworkCameraSpec, VirtualSourceKind, VirtualSourceSpec,
};
use parking_lot::RwLock;

/// Portable monotonic timestamp anchored at first call (zero `libc` dependency).
pub fn monotonic_now() -> Duration {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed()
}

/// Parses USB VID/PID hex pairs from a Windows Media Foundation symbolic link
/// (e.g. `\\?\usb#vid_046d&pid_085c&mi_00#...`).
pub fn parse_usb_vid_pid_from_symlink(symlink: &str) -> (Option<u16>, Option<u16>) {
    let lower = symlink.to_ascii_lowercase();
    let vid = lower
        .find("vid_")
        .and_then(|i| lower.get(i + 4..i + 8))
        .and_then(|hex| u16::from_str_radix(hex, 16).ok());
    let pid = lower
        .find("pid_")
        .and_then(|i| lower.get(i + 4..i + 8))
        .and_then(|hex| u16::from_str_radix(hex, 16).ok());
    (vid, pid)
}

/// Parses USB VID/PID decimal pairs from a macOS AVFoundation `modelID`
/// (e.g. `"UVC Camera VendorID_1133 ProductID_2140"`).
pub fn parse_macos_usb_vid_pid(model_id: &str) -> (Option<u16>, Option<u16>) {
    let parse_after = |needle: &str| -> Option<u16> {
        let idx = model_id.find(needle)?;
        let rest = &model_id[idx + needle.len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u16>().ok()
    };
    (parse_after("VendorID_"), parse_after("ProductID_"))
}

#[cfg(target_os = "macos")]
pub use avfoundation::{AvFoundationBackend, AvFoundationDevice};
#[cfg(target_os = "windows")]
pub use media_foundation::{MediaFoundationBackend, MediaFoundationDevice};
pub use network::{NetworkCameraDevice, device_info_for_network};
pub use phone_link::{
    PHONE_LINK_DEVICE_ID, PhoneLinkDevice, PhoneLinkHub, PhoneLinkServer,
    install_adb_platform_tools, is_adb_available, is_adb_available_in, phone_link_device_info,
    resolve_adb_binary,
};
#[cfg(target_os = "linux")]
pub use pipewire::{PipeWireNodeMatch, discover_pipewire_v4l2_nodes, find_pipewire_node_for_v4l2};
pub use qr::QrMatrix;
pub use rtmp_ingest::{
    RTMP_INGEST_DEVICE_ID, RtmpIngestDevice, RtmpIngestHub, RtmpIngestServer,
    rtmp_ingest_device_info,
};
pub use sources::{
    ImageFileDevice, SCREEN_CAST_DEVICE_ID, ScreenCastDevice, VideoFileDevice,
    device_info_for_virtual_source, screencast_device_info,
};
pub use synthetic::{SYNTHETIC_DEVICE_ID, SyntheticBackend, SyntheticDevice};
#[cfg(target_os = "linux")]
pub use v4l2::{V4l2Backend, V4l2Device};

#[derive(Clone, Debug)]
pub enum HotplugEvent {
    Changed,
}

#[derive(Clone, Debug)]
pub enum CaptureEvent {
    Frame(Frame),
    ControlChanged {
        id: u32,
        value: i64,
        flags: ControlFlags,
    },
    Error(String),
}

pub type FrameSink = Box<dyn Fn(CaptureEvent) + Send + 'static>;

pub struct StreamHandle {
    format: FrameFormat,
    stop_fn: Option<Box<dyn FnOnce() + Send + 'static>>,
    join: Option<JoinHandle<()>>,
}

impl StreamHandle {
    pub fn new(
        format: FrameFormat,
        stop_fn: impl FnOnce() + Send + 'static,
        join: JoinHandle<()>,
    ) -> Self {
        Self {
            format,
            stop_fn: Some(Box::new(stop_fn)),
            join: Some(join),
        }
    }

    pub fn negotiated_format(&self) -> FrameFormat {
        self.format
    }

    pub fn stop(&mut self) {
        if let Some(stop_fn) = self.stop_fn.take() {
            stop_fn();
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub trait CaptureBackend: Send + Sync {
    fn enumerate(&self) -> Result<Vec<DeviceInfo>>;
    fn open(&self, id: &DeviceId) -> Result<Box<dyn CaptureDevice>>;
    fn hotplug(&self) -> Option<Receiver<HotplugEvent>>;
}

pub trait CaptureDevice: Send {
    fn info(&self) -> &DeviceInfo;
    fn formats(&self) -> Result<Vec<FormatCaps>>;
    fn controls(&mut self) -> Result<Vec<ControlDesc>>;
    fn get_control(&self, id: u32) -> Result<i64>;
    fn set_control(&self, id: u32, value: i64) -> Result<i64>;
    fn start(&mut self, fmt: &FrameFormat, sink: FrameSink) -> Result<StreamHandle>;
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
struct StubPlatformBackend;

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
impl CaptureBackend for StubPlatformBackend {
    fn enumerate(&self) -> Result<Vec<DeviceInfo>> {
        Ok(Vec::new())
    }

    fn open(&self, id: &DeviceId) -> Result<Box<dyn CaptureDevice>> {
        bail!(
            "Native OS camera backend is not yet implemented on {} (requested {id})",
            std::env::consts::OS
        )
    }

    fn hotplug(&self) -> Option<Receiver<HotplugEvent>> {
        None
    }
}

fn default_platform_backend() -> Box<dyn CaptureBackend> {
    #[cfg(target_os = "linux")]
    {
        Box::new(V4l2Backend::new())
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(MediaFoundationBackend::new())
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(AvFoundationBackend::new())
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        Box::new(StubPlatformBackend)
    }
}

/// Composite backend combining native OS cameras (Linux PipeWire/V4L2, Windows Media Foundation,
/// macOS AVFoundation), saved Network streams, Phone Link, RTMP ingest, Virtual Sources, and the
/// optional synthetic test generator.
pub struct CompositeCaptureBackend {
    platform: Box<dyn CaptureBackend>,
    synthetic: SyntheticBackend,
    include_synthetic: bool,
    network_cameras: Arc<RwLock<Vec<NetworkCameraSpec>>>,
    virtual_sources: Arc<RwLock<Vec<VirtualSourceSpec>>>,
    phone_hub: Option<PhoneLinkHub>,
    rtmp_hub: Option<RtmpIngestHub>,
}

impl CompositeCaptureBackend {
    pub fn new(include_synthetic: bool) -> Self {
        Self {
            platform: default_platform_backend(),
            synthetic: SyntheticBackend,
            include_synthetic,
            network_cameras: Arc::new(RwLock::new(Vec::new())),
            virtual_sources: Arc::new(RwLock::new(Vec::new())),
            phone_hub: None,
            rtmp_hub: None,
        }
    }

    pub fn with_network_and_phone(
        include_synthetic: bool,
        network_cameras: Arc<RwLock<Vec<NetworkCameraSpec>>>,
        virtual_sources: Arc<RwLock<Vec<VirtualSourceSpec>>>,
        phone_hub: PhoneLinkHub,
        rtmp_hub: RtmpIngestHub,
    ) -> Self {
        Self {
            platform: default_platform_backend(),
            synthetic: SyntheticBackend,
            include_synthetic,
            network_cameras,
            virtual_sources,
            phone_hub: Some(phone_hub),
            rtmp_hub: Some(rtmp_hub),
        }
    }
}

impl CaptureBackend for CompositeCaptureBackend {
    fn enumerate(&self) -> Result<Vec<DeviceInfo>> {
        let mut list = self.platform.enumerate()?;
        for spec in self.network_cameras.read().iter() {
            list.push(device_info_for_network(spec));
        }
        for spec in self.virtual_sources.read().iter() {
            list.push(device_info_for_virtual_source(spec));
        }
        if let Some(hub) = &self.phone_hub
            && (hub.connected_clients() > 0 || hub.frames_received() > 0)
        {
            list.push(phone_link_device_info(None));
        }
        if let Some(hub) = &self.rtmp_hub
            && (hub.publishers() > 0 || hub.frames_received() > 0)
        {
            list.push(rtmp_ingest_device_info(None));
        }
        if self.include_synthetic || list.is_empty() {
            list.extend(self.synthetic.enumerate()?);
        }
        Ok(list)
    }

    fn open(&self, id: &DeviceId) -> Result<Box<dyn CaptureDevice>> {
        if id.as_str() == SYNTHETIC_DEVICE_ID || id.as_str() == "synthetic://0" {
            self.synthetic.open(id)
        } else if id.as_str() == SCREEN_CAST_DEVICE_ID {
            Ok(Box::new(ScreenCastDevice::new()))
        } else if id.as_str() == PHONE_LINK_DEVICE_ID {
            let hub = self
                .phone_hub
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Phone Link is not active"))?;
            Ok(Box::new(hub.open_device()))
        } else if id.as_str() == RTMP_INGEST_DEVICE_ID {
            let hub = self
                .rtmp_hub
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("RTMP Ingest is not active"))?;
            Ok(Box::new(hub.open_device()))
        } else if let Some(spec) = self
            .network_cameras
            .read()
            .iter()
            .find(|s| &s.device_id() == id)
            .cloned()
        {
            Ok(Box::new(NetworkCameraDevice::new(spec)))
        } else if let Some(spec) = self
            .virtual_sources
            .read()
            .iter()
            .find(|s| &s.device_id() == id)
            .cloned()
        {
            match spec.kind.clone() {
                VirtualSourceKind::ImageFile { path } => {
                    Ok(Box::new(ImageFileDevice::new(spec, path)))
                }
                VirtualSourceKind::VideoFile {
                    path,
                    loop_playback,
                } => Ok(Box::new(VideoFileDevice::new(spec, path, loop_playback))),
                VirtualSourceKind::ScreenCast => Ok(Box::new(ScreenCastDevice::new())),
            }
        } else {
            self.platform.open(id)
        }
    }

    fn hotplug(&self) -> Option<Receiver<HotplugEvent>> {
        self.platform.hotplug()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use lecam_core::PixelFormat;

    use super::*;

    #[test]
    fn synthetic_backend_streams_frames_and_updates_controls() {
        let backend = SyntheticBackend;
        let devs = backend.enumerate().expect("enumerate");
        assert_eq!(devs.len(), 1);

        let mut dev = backend.open(&devs[0].id).expect("open");
        let ctrls = dev.controls().expect("controls");
        assert_eq!(ctrls.len(), 3);

        // Switching auto_exposure to manual removes INACTIVE flag on exposure_time_absolute
        assert_eq!(dev.set_control(2, 1).expect("set manual"), 1);
        let updated = dev.controls().expect("controls after manual");
        let exp = updated.iter().find(|c| c.id == 3).unwrap();
        assert!(!exp.flags.contains(ControlFlags::INACTIVE));

        let count = Arc::new(AtomicUsize::new(0));
        let count_cb = Arc::clone(&count);
        let fmt = FrameFormat::new(PixelFormat::Yuyv, 320, 240, 60);
        let mut handle = dev
            .start(
                &fmt,
                Box::new(move |ev| {
                    if let CaptureEvent::Frame(f) = ev {
                        assert_eq!(f.data.len(), 320 * 240 * 2);
                        count_cb.fetch_add(1, Ordering::Relaxed);
                    }
                }),
            )
            .expect("start stream");

        std::thread::sleep(std::time::Duration::from_millis(80));
        handle.stop();
        assert!(count.load(Ordering::Relaxed) >= 2);
    }

    #[test]
    fn parses_windows_usb_vid_pid_symlinks() {
        let symlink = r"\\?\usb#vid_046d&pid_085c&mi_00#7&1a2b3c4d&0&0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\global";
        assert_eq!(
            parse_usb_vid_pid_from_symlink(symlink),
            (Some(0x046d), Some(0x085c))
        );
        assert_eq!(
            parse_usb_vid_pid_from_symlink(r"\\?\root#media#0000"),
            (None, None)
        );
    }

    #[test]
    fn parses_macos_avf_model_id_vid_pid() {
        assert_eq!(
            parse_macos_usb_vid_pid("UVC Camera VendorID_1133 ProductID_2140"),
            (Some(1133), Some(2140))
        );
        assert_eq!(
            parse_macos_usb_vid_pid("FaceTime HD Camera (Built-in)"),
            (None, None)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn v4l2_backend_enumerates_host_without_metadata_nodes() {
        let backend = V4l2Backend::new();
        let devices = backend.enumerate().expect("enumerate v4l2");
        for dev in &devices {
            assert!(
                dev.capabilities.iter().any(|c| c == "VIDEO_CAPTURE"),
                "every enumerated node must support VIDEO_CAPTURE: {dev:?}"
            );
        }
    }
}
