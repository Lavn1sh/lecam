use std::path::Path;
#[cfg(target_os = "linux")]
use std::{
    ffi::{CStr, CString},
    fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::PathBuf,
    process::Command,
};

#[cfg(target_os = "linux")]
use anyhow::Context;
use anyhow::{Result, bail};

#[cfg(target_os = "linux")]
const V4L2_CAP_VIDEO_OUTPUT: u32 = 0x0000_0002;
#[cfg(target_os = "linux")]
const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;
#[cfg(target_os = "linux")]
const V4L2_BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
#[cfg(target_os = "linux")]
const V4L2_FIELD_NONE: u32 = 1;
#[cfg(target_os = "linux")]
const V4L2_PIX_FMT_YUYV: u32 = u32::from_le_bytes(*b"YUYV");
#[cfg(target_os = "linux")]
const V4L2_COLORSPACE_REC709: u32 = 3;

#[cfg(target_os = "linux")]
const VIDIOC_QUERYCAP: libc::c_ulong = 0x8068_5600;
#[cfg(target_os = "linux")]
const VIDIOC_S_FMT: libc::c_ulong = 0xc0d0_5605;
#[cfg(target_os = "linux")]
const VIDIOC_S_PARM: libc::c_ulong = 0xc0cc_5616;

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Fract {
    numerator: u32,
    denominator: u32,
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2OutputParm {
    capability: u32,
    outputmode: u32,
    timeperframe: V4l2Fract,
    extendedmode: u32,
    writebuffers: u32,
    reserved: [u32; 4],
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy)]
union V4l2StreamParmU {
    output: V4l2OutputParm,
    raw_data: [u8; 200],
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2StreamParm {
    type_: u32,
    parm: V4l2StreamParmU,
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy)]
union V4l2FormatU {
    pix: V4l2PixFormat,
    raw_data: [u8; 200],
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Format {
    type_: u32,
    _pad: u32,
    fmt: V4l2FormatU,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopbackDeviceInfo {
    pub path: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopbackModuleCheck {
    pub installed: bool,
    pub kernel_release: String,
    pub install_hint_cmd: String,
}

/// Checks whether `v4l2loopback` is already loaded or present in `/lib/modules/<uname -r>` so the
/// UI can guide the user to install `v4l2loopback-dkms` instead of failing with `modprobe: FATAL`.
#[cfg(target_os = "linux")]
pub fn check_v4l2loopback_module() -> LoopbackModuleCheck {
    let kernel_release = current_kernel_release();
    let already_loaded = Path::new("/sys/module/v4l2loopback").exists();

    let in_modules_dep = if kernel_release.is_empty() {
        false
    } else {
        let dep_path = Path::new("/lib/modules")
            .join(&kernel_release)
            .join("modules.dep");
        fs::read_to_string(dep_path)
            .map(|s| s.contains("v4l2loopback.ko"))
            .unwrap_or(false)
    };

    LoopbackModuleCheck {
        installed: already_loaded || in_modules_dep,
        kernel_release,
        install_hint_cmd: detect_distro_loopback_install_cmd(),
    }
}

#[cfg(not(target_os = "linux"))]
pub fn check_v4l2loopback_module() -> LoopbackModuleCheck {
    LoopbackModuleCheck {
        installed: false,
        kernel_release: String::new(),
        install_hint_cmd: String::new(),
    }
}

#[cfg(target_os = "linux")]
fn current_kernel_release() -> String {
    let mut uts: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut uts) } == 0 {
        let bytes: &[u8] = unsafe {
            std::slice::from_raw_parts(uts.release.as_ptr().cast::<u8>(), uts.release.len())
        };
        c_bytes_to_str(bytes)
    } else {
        String::new()
    }
}

#[cfg(target_os = "linux")]
fn detect_distro_loopback_install_cmd() -> String {
    if let Ok(os_rel) = fs::read_to_string("/etc/os-release") {
        let lower = os_rel.to_ascii_lowercase();
        if lower.contains("id=arch") || lower.contains("id_like=arch") {
            return "sudo pacman -S v4l2loopback-dkms linux-headers".to_owned();
        }
        if lower.contains("ubuntu") || lower.contains("debian") {
            return "sudo apt install v4l2loopback-dkms".to_owned();
        }
        if lower.contains("fedora") {
            return "sudo dnf install v4l2loopback".to_owned();
        }
        if lower.contains("opensuse") || lower.contains("suse") {
            return "sudo zypper install v4l2loopback-kmp-default".to_owned();
        }
    }
    "sudo pacman -S v4l2loopback-dkms linux-headers".to_owned()
}

#[cfg(target_os = "linux")]
pub fn discover_v4l2loopback_devices() -> Vec<LoopbackDeviceInfo> {
    let mut nodes: Vec<(u32, String)> = Vec::new();
    let Ok(entries) = fs::read_dir("/dev") else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if let Some(num_s) = s.strip_prefix("video")
            && let Ok(num) = num_s.parse::<u32>()
        {
            nodes.push((num, format!("/dev/{s}")));
        }
    }
    nodes.sort_by_key(|(n, _)| *n);

    let mut out = Vec::new();
    for (_, path) in nodes {
        let Ok(c_path) = CString::new(path.as_str()) else {
            continue;
        };
        let raw = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            continue;
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let mut cap: V4l2Capability = unsafe { std::mem::zeroed() };
        if unsafe { libc::ioctl(fd.as_raw_fd(), VIDIOC_QUERYCAP, &mut cap) } == 0 {
            let driver = c_bytes_to_str(&cap.driver);
            let caps = if (cap.capabilities & V4L2_CAP_DEVICE_CAPS) != 0 {
                cap.device_caps
            } else {
                cap.capabilities
            };
            if driver == "v4l2 loopback" && (caps & V4L2_CAP_VIDEO_OUTPUT) != 0 {
                let card = c_bytes_to_str(&cap.card);
                out.push(LoopbackDeviceInfo {
                    label: if card.is_empty() {
                        path.clone()
                    } else {
                        format!("{card} ({path})")
                    },
                    path,
                });
            }
        }
    }
    out
}

#[cfg(not(target_os = "linux"))]
pub fn discover_v4l2loopback_devices() -> Vec<LoopbackDeviceInfo> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn c_bytes_to_str(bytes: &[u8]) -> String {
    if let Ok(cstr) = CStr::from_bytes_until_nul(bytes) {
        cstr.to_string_lossy().trim().to_owned()
    } else {
        String::from_utf8_lossy(bytes).trim().to_owned()
    }
}

/// Returns the recommended copyable `modprobe` command for the UI setup assistant.
pub fn v4l2loopback_modprobe_command(video_nr: u32, label: &str) -> String {
    format!(
        "sudo modprobe v4l2loopback devices=1 video_nr={video_nr} card_label=\"{label}\" exclusive_caps=1"
    )
}

/// Returns a persistent `/etc/modprobe.d/lecam-v4l2loopback.conf` snippet.
pub fn v4l2loopback_persistent_config_snippet(video_nr: u32, label: &str) -> String {
    format!(
        "# /etc/modules-load.d/lecam-v4l2loopback.conf\nv4l2loopback\n\n# /etc/modprobe.d/lecam-v4l2loopback.conf\noptions v4l2loopback devices=1 video_nr={video_nr} card_label=\"{label}\" exclusive_caps=1\n"
    )
}

/// Explicitly invokes `pkexec modprobe v4l2loopback ...` ONLY when triggered by user click.
#[cfg(target_os = "linux")]
pub fn load_v4l2loopback_via_pkexec(video_nr: u32, label: &str) -> Result<()> {
    let chk = check_v4l2loopback_module();
    if !chk.installed {
        bail!(
            "v4l2loopback is not installed for kernel {}. Install it with `{}` (or use PipeWire Camera in OBS without kernel modules).",
            chk.kernel_release,
            chk.install_hint_cmd
        );
    }

    let status = Command::new("pkexec")
        .arg("modprobe")
        .arg("v4l2loopback")
        .arg("devices=1")
        .arg(format!("video_nr={video_nr}"))
        .arg(format!("card_label={label}"))
        .arg("exclusive_caps=1")
        .status()
        .context("failed launching pkexec")?;
    if !status.success() {
        bail!("pkexec modprobe v4l2loopback exited with {status}");
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn load_v4l2loopback_via_pkexec(_video_nr: u32, _label: &str) -> Result<()> {
    bail!("v4l2loopback is Linux-only")
}

#[cfg(target_os = "linux")]
pub struct V4l2LoopbackSink {
    path: String,
    fd: OwnedFd,
    width: u32,
    height: u32,
    fps: u32,
    paused_image_path: Option<PathBuf>,
    paused_frame: Vec<u8>,
    last_frame: Vec<u8>,
}

#[cfg(target_os = "linux")]
impl V4l2LoopbackSink {
    pub fn open(
        path: &str,
        width: u32,
        height: u32,
        fps: u32,
        paused_image: Option<&Path>,
    ) -> Result<Self> {
        let width = (width & !1).max(16);
        let height = (height & !1).max(16);
        let fps = fps.clamp(5, 120);
        let c_path = CString::new(path).context("invalid loopback device path")?;
        let raw = unsafe { libc::open(c_path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if raw < 0 {
            bail!(
                "failed opening v4l2loopback {}: {}",
                path,
                io::Error::last_os_error()
            );
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let mut sink = Self {
            path: path.to_owned(),
            fd,
            width: 0,
            height: 0,
            fps,
            paused_image_path: paused_image.map(Path::to_path_buf),
            paused_frame: Vec::new(),
            last_frame: Vec::new(),
        };
        sink.configure_format(width, height)?;
        // Immediately seed 2 frames on open so `exclusive_caps=1` exposes `VIDEO_CAPTURE` with
        // valid buffers instantaneously for Chrome / Google Meet / Firefox / OBS readers.
        let _ = sink.write_keepalive(true);
        let _ = sink.write_keepalive(true);
        Ok(sink)
    }

    pub fn set_paused_image(&mut self, paused_image: Option<&Path>) {
        let next = paused_image.map(Path::to_path_buf);
        if self.paused_image_path != next {
            self.paused_image_path = next;
            if self.width >= 16 && self.height >= 16 {
                self.paused_frame = build_paused_yuyv_frame(
                    self.width,
                    self.height,
                    self.paused_image_path.as_deref(),
                );
            }
        }
    }

    pub fn device_path(&self) -> &str {
        &self.path
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn configure_format(&mut self, width: u32, height: u32) -> Result<()> {
        let width = (width & !1).max(16);
        let height = (height & !1).max(16);
        if self.width == width && self.height == height {
            return Ok(());
        }
        let mut fmt: V4l2Format = unsafe { std::mem::zeroed() };
        fmt.type_ = V4L2_BUF_TYPE_VIDEO_OUTPUT;
        fmt.fmt.pix = V4l2PixFormat {
            width,
            height,
            pixelformat: V4L2_PIX_FMT_YUYV,
            field: V4L2_FIELD_NONE,
            bytesperline: width * 2,
            sizeimage: width * height * 2,
            colorspace: V4L2_COLORSPACE_REC709,
            priv_: 0,
            flags: 0,
            ycbcr_enc: 0,
            quantization: 0,
            xfer_func: 0,
        };
        if unsafe { libc::ioctl(self.fd.as_raw_fd(), VIDIOC_S_FMT, &mut fmt) } < 0 {
            bail!(
                "VIDIOC_S_FMT (VIDEO_OUTPUT) failed on {}: {}",
                self.path,
                io::Error::last_os_error()
            );
        }

        // Set nominal output frame rate so WebRTC / Chrome / Firefox see a valid 30 fps interval.
        let mut parm: V4l2StreamParm = unsafe { std::mem::zeroed() };
        parm.type_ = V4L2_BUF_TYPE_VIDEO_OUTPUT;
        parm.parm.output.timeperframe = V4l2Fract {
            numerator: 1,
            denominator: self.fps.clamp(5, 120),
        };
        let _ = unsafe { libc::ioctl(self.fd.as_raw_fd(), VIDIOC_S_PARM, &mut parm) };

        self.width = width;
        self.height = height;
        self.paused_frame =
            build_paused_yuyv_frame(width, height, self.paused_image_path.as_deref());
        self.last_frame.clear();
        Ok(())
    }

    pub fn write_yuyv(&mut self, yuyv: &[u8], width: u32, height: u32, paused: bool) -> Result<()> {
        self.configure_format(width, height)?;
        let expected = (self.width * self.height * 2) as usize;
        let payload = if paused || yuyv.len() < expected {
            &self.paused_frame[..expected]
        } else {
            self.last_frame.clear();
            self.last_frame.extend_from_slice(&yuyv[..expected]);
            &self.last_frame[..expected]
        };
        self.write_raw_payload(payload)
    }

    /// Writes a keep-alive frame (repeating the last good frame or the paused slate) so browsers
    /// reading `/dev/video10` never time out during camera pauses or resolution switches.
    pub fn write_keepalive(&mut self, paused: bool) -> Result<()> {
        let expected = (self.width * self.height * 2) as usize;
        if expected == 0 || self.paused_frame.len() < expected {
            return Ok(());
        }
        let payload = if paused || self.last_frame.len() < expected {
            &self.paused_frame[..expected]
        } else {
            &self.last_frame[..expected]
        };
        self.write_raw_payload(payload)
    }

    fn write_raw_payload(&self, payload: &[u8]) -> Result<()> {
        let rc = unsafe {
            libc::write(
                self.fd.as_raw_fd(),
                payload.as_ptr().cast::<libc::c_void>(),
                payload.len(),
            )
        };
        if rc < 0 {
            bail!(
                "v4l2loopback write failed on {}: {}",
                self.path,
                io::Error::last_os_error()
            );
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
pub struct V4l2LoopbackSink;

#[cfg(not(target_os = "linux"))]
impl V4l2LoopbackSink {
    pub fn open(
        _path: &str,
        _width: u32,
        _height: u32,
        _fps: u32,
        _paused_image: Option<&Path>,
    ) -> Result<Self> {
        bail!("v4l2loopback is Linux-only")
    }

    pub fn set_paused_image(&mut self, _paused_image: Option<&Path>) {}

    pub fn device_path(&self) -> &str {
        ""
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (0, 0)
    }

    pub fn write_yuyv(
        &mut self,
        _yuyv: &[u8],
        _width: u32,
        _height: u32,
        _paused: bool,
    ) -> Result<()> {
        bail!("v4l2loopback is Linux-only")
    }

    pub fn write_keepalive(&mut self, _paused: bool) -> Result<()> {
        Ok(())
    }
}

/// Generates a dark-slate "Camera Paused" YUYV frame with a centered geometric camera-off icon.
pub fn generate_paused_yuyv_frame(width: u32, height: u32) -> Vec<u8> {
    let w = (width & !1) as usize;
    let h = height as usize;
    let mut buf = vec![0u8; w * h * 2];

    let cx = w as i32 / 2;
    let cy = h as i32 / 2;
    let box_w = (w.min(h) as i32 / 5).max(16);
    let box_h = (box_w * 2 / 3).max(10);

    for y in 0..h {
        for mx in 0..(w / 2) {
            let x = (mx * 2) as i32;
            let yi = y as i32;
            let dx = x - cx;
            let dy = yi - cy;

            let in_body = dx.abs() <= box_w && dy.abs() <= box_h;
            let on_border = in_body && (dx.abs() >= box_w - 3 || dy.abs() >= box_h - 3);
            let on_slash = dx.abs() <= box_w + 14 && dy.abs() <= box_w + 14 && (dx + dy).abs() <= 3;

            let (yv, u, v) = if on_slash {
                (110u8, 105u8, 205u8)
            } else if on_border {
                (165u8, 134u8, 124u8)
            } else if in_body {
                (44u8, 132u8, 126u8)
            } else {
                (30u8, 132u8, 126u8)
            };

            let idx = (y * (w / 2) + mx) * 4;
            buf[idx..idx + 4].copy_from_slice(&[yv, u, yv, v]);
        }
    }
    buf
}

/// Generates a dark-slate "Camera Paused" BGRA8 frame matching `generate_paused_yuyv_frame`.
pub fn generate_paused_bgra_frame(width: u32, height: u32) -> Vec<u8> {
    let w = (width & !1) as usize;
    let h = height as usize;
    let mut buf = vec![0u8; w * h * 4];

    let cx = w as i32 / 2;
    let cy = h as i32 / 2;
    let box_w = (w.min(h) as i32 / 5).max(16);
    let box_h = (box_w * 2 / 3).max(10);

    for y in 0..h {
        for x in 0..w {
            let dx = x as i32 - cx;
            let dy = y as i32 - cy;
            let in_body = dx.abs() <= box_w && dy.abs() <= box_h;
            let on_border = in_body && (dx.abs() >= box_w - 3 || dy.abs() >= box_h - 3);
            let on_slash = dx.abs() <= box_w + 14 && dy.abs() <= box_w + 14 && (dx + dy).abs() <= 3;

            let bgra = if on_slash {
                [88u8, 84, 224, 255]
            } else if on_border {
                [196u8, 186, 178, 255]
            } else if in_body {
                [52u8, 44, 40, 255]
            } else {
                [34u8, 28, 25, 255]
            };

            let idx = (y * w + x) * 4;
            buf[idx..idx + 4].copy_from_slice(&bgra);
        }
    }
    buf
}

fn decode_custom_slate_image(path: &Path) -> Option<image::DynamicImage> {
    let mut reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    reader.no_limits();
    reader.decode().ok()
}

/// Loads and cover-scales an optional custom privacy slate image (PNG/JPEG/WebP) to BGRA8,
/// falling back cleanly to the built-in geometric camera-off slate if absent or unreadable.
pub fn build_paused_bgra_frame(width: u32, height: u32, custom_path: Option<&Path>) -> Vec<u8> {
    let w = (width & !1).max(16);
    let h = (height & !1).max(16);
    if let Some(path) = custom_path
        && let Some(img) = decode_custom_slate_image(path)
    {
        let resized = img
            .resize_to_fill(w, h, image::imageops::FilterType::Triangle)
            .to_rgba8();
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for px in resized.as_raw().as_chunks::<4>().0 {
            bgra.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
        return bgra;
    }
    generate_paused_bgra_frame(w, h)
}

/// Builds a YUYV privacy slate from a custom image path when available, falling back to the
/// built-in dark slate graphic.
pub fn build_paused_yuyv_frame(width: u32, height: u32, custom_path: Option<&Path>) -> Vec<u8> {
    let w = (width & !1).max(16);
    let h = (height & !1).max(16);
    if let Some(path) = custom_path
        && let Some(img) = decode_custom_slate_image(path)
    {
        let resized = img
            .resize_to_fill(w, h, image::imageops::FilterType::Triangle)
            .to_rgb8();
        let raw = resized.as_raw();
        let mut out = vec![0u8; (w as usize) * (h as usize) * 2];
        for row in 0..(h as usize) {
            let src_row = row * (w as usize) * 3;
            let dst_row = row * (w as usize) * 2;
            for col in (0..(w as usize)).step_by(2) {
                let i0 = src_row + col * 3;
                let i1 = i0 + 3;
                let (r0, g0, b0) = (raw[i0] as f32, raw[i0 + 1] as f32, raw[i0 + 2] as f32);
                let (r1, g1, b1) = (raw[i1] as f32, raw[i1 + 1] as f32, raw[i1 + 2] as f32);
                let y0 = (0.299 * r0 + 0.587 * g0 + 0.114 * b0).clamp(0.0, 255.0) as u8;
                let y1 = (0.299 * r1 + 0.587 * g1 + 0.114 * b1).clamp(0.0, 255.0) as u8;
                let rm = 0.5 * (r0 + r1);
                let gm = 0.5 * (g0 + g1);
                let bm = 0.5 * (b0 + b1);
                let u = (-0.168736 * rm - 0.331264 * gm + 0.5 * bm + 128.0).clamp(0.0, 255.0) as u8;
                let v = (0.5 * rm - 0.418688 * gm - 0.081312 * bm + 128.0).clamp(0.0, 255.0) as u8;
                let d = dst_row + col * 2;
                out[d..d + 4].copy_from_slice(&[y0, u, y1, v]);
            }
        }
        return out;
    }
    generate_paused_yuyv_frame(w, h)
}
