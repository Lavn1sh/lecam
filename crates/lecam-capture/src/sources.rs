//! Optional Virtual Input Sources for LeCam:
//! - Static Image File (PNG / JPEG / WebP / AVIF) rendered once to NV12 and emitted at 30 fps.
//! - Looping Video File (MP4 / MKV / WebM) via GStreamer `uridecodebin` with seamless EOS looping.
//! - Screen / Window Capture (Wayland & X11) via `xdg-desktop-portal` (`ashpd`) + GStreamer `pipewiresrc`.

#[cfg(target_os = "linux")]
use std::{os::fd::AsRawFd, sync::OnceLock};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

#[cfg(target_os = "linux")]
use anyhow::anyhow;
use anyhow::{Context, Result, bail};
#[cfg(target_os = "linux")]
use gstreamer as gst;
#[cfg(target_os = "linux")]
use gstreamer::prelude::*;
#[cfg(target_os = "linux")]
use gstreamer_app as gst_app;
use lecam_core::{
    BackendKind, ColorInfo, ControlDesc, DeviceInfo, FormatCaps, Fraction, Frame, FrameFormat,
    FramePool, PixelFormat, SizeCaps, VirtualSourceKind, VirtualSourceSpec,
};

use crate::{CaptureDevice, CaptureEvent, FrameSink, StreamHandle, monotonic_now};

pub const SCREEN_CAST_DEVICE_ID: &str = "vsrc://screencast";

#[cfg(target_os = "linux")]
static GST_INIT: OnceLock<Result<(), String>> = OnceLock::new();

#[cfg(target_os = "linux")]
fn ensure_gst_init() -> Result<()> {
    match GST_INIT.get_or_init(|| gst::init().map_err(|e| e.to_string())) {
        Ok(()) => Ok(()),
        Err(msg) => Err(anyhow!("GStreamer init failed: {msg}")),
    }
}

pub fn device_info_for_virtual_source(spec: &VirtualSourceSpec) -> DeviceInfo {
    let (path, driver) = match &spec.kind {
        VirtualSourceKind::ImageFile { path } => {
            (path.display().to_string(), "lecam-virtual-image".to_owned())
        }
        VirtualSourceKind::VideoFile { path, .. } => {
            (path.display().to_string(), "lecam-virtual-video".to_owned())
        }
        VirtualSourceKind::ScreenCast => (
            SCREEN_CAST_DEVICE_ID.to_owned(),
            "xdg-portal-screencast".to_owned(),
        ),
    };
    DeviceInfo {
        id: spec.device_id(),
        path,
        name: spec.name.clone(),
        driver,
        bus_info: "virtual-source".to_owned(),
        driver_version: env!("CARGO_PKG_VERSION").to_owned(),
        capabilities: vec!["VIDEO_CAPTURE".to_owned(), "VIRTUAL_SOURCE".to_owned()],
        usb_vendor_id: None,
        usb_product_id: None,
        serial: None,
        media_node: None,
        backend: BackendKind::VirtualSource,
        is_loopback: false,
    }
}

pub fn screencast_device_info() -> DeviceInfo {
    device_info_for_virtual_source(&VirtualSourceSpec {
        id: "screencast".to_owned(),
        name: "Screen / Window Share".to_owned(),
        kind: VirtualSourceKind::ScreenCast,
    })
}

/// Converts packed RGBA8 pixels into NV12 (BT.601 studio-range) once for zero-cost static image playback.
pub fn rgba_to_nv12(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = (width & !1) as usize;
    let h = (height & !1) as usize;
    let stride = (width as usize) * 4;
    let y_len = w * h;
    let mut out = vec![0u8; y_len + y_len / 2];

    for y in 0..h {
        let row = y * stride;
        let y_row = y * w;
        for x in 0..w {
            let p = row + x * 4;
            let r = f32::from(rgba[p]);
            let g = f32::from(rgba[p + 1]);
            let b = f32::from(rgba[p + 2]);
            let luma = (0.257 * r + 0.504 * g + 0.098 * b + 16.0).clamp(0.0, 255.0);
            out[y_row + x] = luma.round() as u8;
        }
    }

    let uv_base = y_len;
    for y in (0..h).step_by(2) {
        let uv_row = uv_base + (y / 2) * w;
        for x in (0..w).step_by(2) {
            let mut r_sum = 0.0f32;
            let mut g_sum = 0.0f32;
            let mut b_sum = 0.0f32;
            for dy in 0..2 {
                let row = (y + dy) * stride;
                for dx in 0..2 {
                    let p = row + (x + dx) * 4;
                    r_sum += f32::from(rgba[p]);
                    g_sum += f32::from(rgba[p + 1]);
                    b_sum += f32::from(rgba[p + 2]);
                }
            }
            let r = r_sum * 0.25;
            let g = g_sum * 0.25;
            let b = b_sum * 0.25;
            let u = (-0.148 * r - 0.291 * g + 0.439 * b + 128.0).clamp(0.0, 255.0);
            let v = (0.439 * r - 0.368 * g - 0.071 * b + 128.0).clamp(0.0, 255.0);
            out[uv_row + x] = u.round() as u8;
            out[uv_row + x + 1] = v.round() as u8;
        }
    }
    out
}

pub struct ImageFileDevice {
    path: PathBuf,
    info: DeviceInfo,
    pool: FramePool,
}

impl ImageFileDevice {
    pub fn new(spec: VirtualSourceSpec, path: PathBuf) -> Self {
        let info = device_info_for_virtual_source(&spec);
        Self {
            path,
            info,
            pool: FramePool::new(3),
        }
    }
}

impl CaptureDevice for ImageFileDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn formats(&self) -> Result<Vec<FormatCaps>> {
        let (w, h) = image::ImageReader::open(&self.path)
            .ok()
            .and_then(|r| r.with_guessed_format().ok())
            .and_then(|r| r.into_dimensions().ok())
            .map(|(w, h)| compute_even_image_dims(w, h))
            .unwrap_or((1280, 720));
        Ok(vec![FormatCaps {
            fourcc: PixelFormat::Rgba,
            description: "Static Image (RGBA lossless)".to_owned(),
            sizes: vec![SizeCaps {
                width: w,
                height: h,
                intervals: vec![Fraction::from_fps(30)],
                stepwise: false,
            }],
        }])
    }

    fn controls(&mut self) -> Result<Vec<ControlDesc>> {
        Ok(Vec::new())
    }

    fn get_control(&self, id: u32) -> Result<i64> {
        bail!("image source has no hardware control {id}")
    }

    fn set_control(&self, id: u32, _value: i64) -> Result<i64> {
        bail!("image source has no hardware control {id}")
    }

    fn start(&mut self, _fmt: &FrameFormat, sink: FrameSink) -> Result<StreamHandle> {
        let mut reader = image::ImageReader::open(&self.path)
            .with_context(|| format!("failed opening image source {}", self.path.display()))?
            .with_guessed_format()
            .with_context(|| {
                format!("could not detect image format for {}", self.path.display())
            })?;
        reader.no_limits();
        let img = reader
            .decode()
            .with_context(|| format!("failed decoding image {}", self.path.display()))?;

        let (w, h) = compute_even_image_dims(img.width(), img.height());
        let prepared = if img.width() != w || img.height() != h {
            img.resize_exact(w, h, image::imageops::FilterType::Triangle)
        } else {
            img
        };
        let rgba = Arc::new(prepared.to_rgba8().into_raw());

        let negotiated = FrameFormat {
            fourcc: PixelFormat::Rgba,
            width: w,
            height: h,
            interval: Fraction::from_fps(30),
            colorspace: ColorInfo::default(),
        };

        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let pool = self.pool.clone();

        let join = thread::Builder::new()
            .name("lecam-img-source".to_owned())
            .spawn(move || {
                let mut seq = 0u64;
                while !stop_worker.load(Ordering::Acquire) {
                    let data = pool.acquire_from_slice(&rgba);
                    sink(CaptureEvent::Frame(Frame {
                        format: negotiated,
                        data,
                        ts: monotonic_now(),
                        seq,
                    }));
                    seq = seq.wrapping_add(1);
                    thread::sleep(Duration::from_millis(33));
                }
            })
            .context("failed spawning image source thread")?;

        Ok(StreamHandle::new(
            negotiated,
            move || stop.store(true, Ordering::Release),
            join,
        ))
    }
}

/// Computes aspect-preserving even `(width, height)` clamped safely into `16..=1920` × `16..=1080`.
fn compute_even_image_dims(orig_w: u32, orig_h: u32) -> (u32, u32) {
    let ow = orig_w.max(1) as f64;
    let oh = orig_h.max(1) as f64;
    let scale = (1920.0 / ow).min(1080.0 / oh).min(1.0);
    let w = (((ow * scale).round() as u32) & !1).clamp(16, 1920);
    let h = (((oh * scale).round() as u32) & !1).clamp(16, 1080);
    (w, h)
}

pub struct VideoFileDevice {
    path: PathBuf,
    loop_playback: bool,
    info: DeviceInfo,
    pool: FramePool,
}

impl VideoFileDevice {
    pub fn new(spec: VirtualSourceSpec, path: PathBuf, loop_playback: bool) -> Self {
        let info = device_info_for_virtual_source(&spec);
        Self {
            path,
            loop_playback,
            info,
            pool: FramePool::new(4),
        }
    }
}

impl CaptureDevice for VideoFileDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn formats(&self) -> Result<Vec<FormatCaps>> {
        Ok(vec![FormatCaps {
            fourcc: PixelFormat::Nv12,
            description: "Video File (NV12)".to_owned(),
            sizes: vec![SizeCaps {
                width: 1280,
                height: 720,
                intervals: vec![Fraction::from_fps(30)],
                stepwise: false,
            }],
        }])
    }

    fn controls(&mut self) -> Result<Vec<ControlDesc>> {
        Ok(Vec::new())
    }

    fn get_control(&self, id: u32) -> Result<i64> {
        bail!("video file source has no hardware control {id}")
    }

    fn set_control(&self, id: u32, _value: i64) -> Result<i64> {
        bail!("video file source has no hardware control {id}")
    }

    #[cfg(target_os = "linux")]
    fn start(&mut self, fmt: &FrameFormat, sink: FrameSink) -> Result<StreamHandle> {
        ensure_gst_init()?;
        if !self.path.is_file() {
            bail!("Video file not found: {}", self.path.display());
        }
        let abs = std::fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone());
        let uri = gst::glib::filename_to_uri(&abs, None)
            .map_err(|e| anyhow!("Invalid video file URI: {e}"))?;
        let escaped = uri.as_str().replace('\\', "\\\\").replace('"', "\\\"");
        let desc = format!(
            "uridecodebin uri=\"{escaped}\" ! videoconvert ! video/x-raw,format=NV12 ! appsink name=sink sync=true max-buffers=1 drop=true enable-last-sample=false"
        );
        let pipeline = gst::parse::launch(&desc)
            .with_context(|| format!("failed launching video file pipeline: {desc}"))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("parsed element was not a GstPipeline"))?;

        let appsink = pipeline
            .by_name("sink")
            .context("missing appsink")?
            .downcast::<gst_app::AppSink>()
            .map_err(|_| anyhow!("sink not AppSink"))?;

        pipeline
            .set_state(gst::State::Playing)
            .context("failed playing video file source")?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let pool = self.pool.clone();
        let loop_playback = self.loop_playback;
        let negotiated = *fmt;

        let join = thread::Builder::new()
            .name("lecam-vid-source".to_owned())
            .spawn(move || {
                let bus = pipeline.bus();
                let mut seq = 0u64;
                while !stop_worker.load(Ordering::Acquire) {
                    if let Some(sample) =
                        appsink.try_pull_sample(Some(gst::ClockTime::from_mseconds(120)))
                        && let Some(frame) = gst_nv12_sample_to_frame(&sample, &pool, seq)
                    {
                        seq = seq.wrapping_add(1);
                        sink(CaptureEvent::Frame(frame));
                    }
                    if let Some(bus) = &bus
                        && let Some(msg) =
                            bus.pop_filtered(&[gst::MessageType::Eos, gst::MessageType::Error])
                    {
                        match msg.view() {
                            gst::MessageView::Eos(_) if loop_playback => {
                                let _ = pipeline.seek_simple(
                                    gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
                                    gst::ClockTime::ZERO,
                                );
                            }
                            gst::MessageView::Error(e) => {
                                sink(CaptureEvent::Error(format!(
                                    "Video playback error: {}",
                                    e.error()
                                )));
                                break;
                            }
                            _ => break,
                        }
                    }
                }
                let _ = pipeline.set_state(gst::State::Null);
            })
            .context("failed spawning video source thread")?;

        Ok(StreamHandle::new(
            negotiated,
            move || stop.store(true, Ordering::Release),
            join,
        ))
    }

    #[cfg(not(target_os = "linux"))]
    fn start(&mut self, _fmt: &FrameFormat, _sink: FrameSink) -> Result<StreamHandle> {
        let _ = (&self.path, self.loop_playback, &self.pool);
        bail!(
            "Looping video file source on {} is scheduled for the native media track (static image sources already work!)",
            std::env::consts::OS
        )
    }
}

/// Screen / Window Capture (Linux: `xdg-desktop-portal` + PipeWire; Windows: Win32 Desktop Capture; macOS: ScreenCaptureKit).
pub struct ScreenCastDevice {
    info: DeviceInfo,
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "windows", target_os = "macos")),
        allow(dead_code)
    )]
    pool: FramePool,
}

impl ScreenCastDevice {
    pub fn new() -> Self {
        Self {
            info: screencast_device_info(),
            pool: FramePool::new(4),
        }
    }
}

impl Default for ScreenCastDevice {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureDevice for ScreenCastDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn formats(&self) -> Result<Vec<FormatCaps>> {
        Ok(vec![FormatCaps {
            fourcc: PixelFormat::Nv12,
            description: "Portal Screen / Window Share (NV12)".to_owned(),
            sizes: vec![SizeCaps {
                width: 1920,
                height: 1080,
                intervals: vec![Fraction::from_fps(30)],
                stepwise: false,
            }],
        }])
    }

    fn controls(&mut self) -> Result<Vec<ControlDesc>> {
        Ok(Vec::new())
    }

    fn get_control(&self, id: u32) -> Result<i64> {
        bail!("screen share has no hardware control {id}")
    }

    fn set_control(&self, id: u32, _value: i64) -> Result<i64> {
        bail!("screen share has no hardware control {id}")
    }

    #[cfg(target_os = "linux")]
    fn start(&mut self, fmt: &FrameFormat, sink: FrameSink) -> Result<StreamHandle> {
        ensure_gst_init()?;
        if gst::ElementFactory::find("pipewiresrc").is_none() {
            bail!(
                "GStreamer plugin `pipewiresrc` (gst-plugin-pipewire) is required for Screen / Window capture"
            );
        }

        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let pool = self.pool.clone();
        let negotiated = *fmt;

        // Launch portal negotiation inside the worker thread so the UI never freezes while the
        // user picks a monitor or window in the native desktop portal dialog.
        let join = thread::Builder::new()
            .name("lecam-screencast".to_owned())
            .spawn(move || {
                if let Err(err) = run_screencast_session(stop_worker, pool, &sink) {
                    sink(CaptureEvent::Error(format!("Screen share: {err}")));
                }
            })
            .context("failed spawning screen capture thread")?;

        Ok(StreamHandle::new(
            negotiated,
            move || stop.store(true, Ordering::Release),
            join,
        ))
    }

    #[cfg(target_os = "windows")]
    fn start(&mut self, fmt: &FrameFormat, sink: FrameSink) -> Result<StreamHandle> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let pool = self.pool.clone();
        let negotiated = *fmt;

        let join = thread::Builder::new()
            .name("lecam-win-screen".to_owned())
            .spawn(move || {
                if let Err(err) = run_windows_desktop_capture(stop_worker, pool, &sink) {
                    sink(CaptureEvent::Error(format!(
                        "Windows screen capture: {err}"
                    )));
                }
            })
            .context("failed spawning Windows screen capture thread")?;

        Ok(StreamHandle::new(
            negotiated,
            move || stop.store(true, Ordering::Release),
            join,
        ))
    }

    #[cfg(target_os = "macos")]
    fn start(&mut self, fmt: &FrameFormat, sink: FrameSink) -> Result<StreamHandle> {
        crate::avfoundation::start_macos_screencast(fmt, self.pool.clone(), sink)
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    fn start(&mut self, _fmt: &FrameFormat, _sink: FrameSink) -> Result<StreamHandle> {
        bail!(
            "Screen / Window capture is not supported on {}",
            std::env::consts::OS
        )
    }
}

#[cfg(target_os = "windows")]
fn run_windows_desktop_capture(
    stop: Arc<AtomicBool>,
    pool: FramePool,
    sink: &FrameSink,
) -> Result<()> {
    use std::ffi::c_void;
    use windows::Win32::{
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap,
            CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits,
            ReleaseDC, SRCCOPY, SelectObject,
        },
        UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN},
    };

    let raw_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(16) as u32;
    let raw_h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(16) as u32;
    let w = (raw_w & !1).max(16);
    let h = (raw_h & !1).max(16);

    let screen_dc = unsafe { GetDC(None) };
    if screen_dc.is_invalid() {
        bail!("GetDC(desktop) failed");
    }
    let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
    let bmp = unsafe { CreateCompatibleBitmap(screen_dc, w as i32, h as i32) };
    let old_obj = unsafe { SelectObject(mem_dc, bmp.into()) };

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bgra = vec![0u8; (w * h * 4) as usize];
    let mut seq = 0u64;
    let frame_period = Duration::from_millis(33);

    while !stop.load(Ordering::Acquire) {
        let t0 = std::time::Instant::now();
        let ok = unsafe {
            BitBlt(
                mem_dc,
                0,
                0,
                w as i32,
                h as i32,
                Some(screen_dc),
                0,
                0,
                SRCCOPY,
            )
        }
        .is_ok();
        if ok {
            let lines = unsafe {
                GetDIBits(
                    mem_dc,
                    bmp,
                    0,
                    h,
                    Some(bgra.as_mut_ptr() as *mut c_void),
                    &mut bmi,
                    DIB_RGB_COLORS,
                )
            };
            if lines > 0 {
                // Emit top-down 32-bit BGRA directly into the GPU shader pipeline.
                let data = pool.acquire_from_slice(&bgra);
                seq = seq.wrapping_add(1);
                sink(CaptureEvent::Frame(Frame {
                    format: FrameFormat {
                        fourcc: PixelFormat::Bgra,
                        width: w,
                        height: h,
                        interval: Fraction::from_fps(30),
                        colorspace: ColorInfo::default(),
                    },
                    data,
                    ts: monotonic_now(),
                    seq,
                }));
            }
        }
        if let Some(rem) = frame_period.checked_sub(t0.elapsed()) {
            thread::sleep(rem);
        }
    }

    unsafe {
        let _ = SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn run_screencast_session(stop: Arc<AtomicBool>, pool: FramePool, sink: &FrameSink) -> Result<()> {
    use ashpd::desktop::{
        CreateSessionOptions,
        screencast::{
            CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType,
            StartCastOptions,
        },
    };

    let (session, pw_fd, node_id) = smol::block_on(async {
        let proxy = Screencast::new()
            .await
            .context("xdg-desktop-portal ScreenCast unavailable")?;
        let session = proxy
            .create_session(CreateSessionOptions::default())
            .await
            .context("failed creating ScreenCast session")?;
        let opts = SelectSourcesOptions::default()
            .set_cursor_mode(CursorMode::EMBEDDED)
            .set_multiple(false)
            .set_sources(SourceType::MONITOR | SourceType::WINDOW);
        proxy
            .select_sources(&session, opts)
            .await
            .context("failed selecting ScreenCast sources")?
            .response()
            .context("SelectSources request failed")?;
        let streams = proxy
            .start(&session, None, StartCastOptions::default())
            .await
            .context("failed starting ScreenCast")?
            .response()
            .context("Screen share cancelled")?;
        let node_id = streams
            .streams()
            .first()
            .map(|s| s.pipe_wire_node_id())
            .ok_or_else(|| anyhow!("No screen or window was selected"))?;
        let fd = proxy
            .open_pipe_wire_remote(&session, OpenPipeWireRemoteOptions::default())
            .await
            .context("failed opening PipeWire remote fd")?;
        Ok::<_, anyhow::Error>((session, fd, node_id))
    })?;

    if stop.load(Ordering::Acquire) {
        let _ = smol::block_on(session.close());
        return Ok(());
    }

    let raw_fd = pw_fd.as_raw_fd();
    let desc = format!(
        "pipewiresrc fd={raw_fd} path={node_id} do-timestamp=true ! videoconvert ! video/x-raw,format=NV12 ! appsink name=sink sync=false max-buffers=1 drop=true enable-last-sample=false"
    );
    let pipeline = gst::parse::launch(&desc)
        .with_context(|| format!("failed launching ScreenCast pipeline: {desc}"))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("parsed element was not a GstPipeline"))?;
    let appsink = pipeline
        .by_name("sink")
        .context("missing appsink")?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| anyhow!("sink not AppSink"))?;

    pipeline
        .set_state(gst::State::Playing)
        .context("failed starting pipewiresrc ScreenCast")?;

    let bus = pipeline.bus();
    let mut seq = 0u64;
    while !stop.load(Ordering::Acquire) {
        if let Some(sample) = appsink.try_pull_sample(Some(gst::ClockTime::from_mseconds(120)))
            && let Some(frame) = gst_nv12_sample_to_frame(&sample, &pool, seq)
        {
            seq = seq.wrapping_add(1);
            sink(CaptureEvent::Frame(frame));
        }
        if let Some(bus) = &bus
            && let Some(msg) = bus.pop_filtered(&[gst::MessageType::Eos, gst::MessageType::Error])
        {
            match msg.view() {
                gst::MessageView::Error(e) => {
                    sink(CaptureEvent::Error(format!(
                        "Screen share stopped: {}",
                        e.error()
                    )));
                    break;
                }
                gst::MessageView::Eos(_) => break,
                _ => {}
            }
        }
    }

    let _ = pipeline.set_state(gst::State::Null);
    drop(pw_fd);
    let _ = smol::block_on(session.close());
    Ok(())
}

#[cfg(target_os = "linux")]
fn gst_nv12_sample_to_frame(sample: &gst::Sample, pool: &FramePool, seq: u64) -> Option<Frame> {
    let buf = sample.buffer()?;
    let map = buf.map_readable().ok()?;
    let bytes = map.as_slice();
    if bytes.is_empty() {
        return None;
    }
    let caps = sample.caps()?;
    let s = caps.structure(0)?;
    let w = s.get::<i32>("width").ok()?.max(2) as u32;
    let h = s.get::<i32>("height").ok()?.max(2) as u32;
    let data = pool.acquire_from_slice(bytes);
    Some(Frame {
        format: FrameFormat {
            fourcc: PixelFormat::Nv12,
            width: w,
            height: h,
            interval: Fraction::from_fps(30),
            colorspace: ColorInfo::default(),
        },
        data,
        ts: monotonic_now(),
        seq,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_even_image_dims_clamps_odd_and_oversized_screenshots() {
        assert_eq!(compute_even_image_dims(604, 140), (604, 140));
        assert_eq!(compute_even_image_dims(1365, 767), (1364, 766));
        assert_eq!(compute_even_image_dims(3840, 2160), (1920, 1080));
        assert_eq!(compute_even_image_dims(3000, 10), (1920, 16));
    }

    #[test]
    fn rgba_to_nv12_produces_exact_plane_size_and_luma() {
        // 4x4 pure white RGBA image -> Y ~ 235, UV ~ 128
        let rgba = vec![255u8; 4 * 4 * 4];
        let nv12 = rgba_to_nv12(&rgba, 4, 4);
        assert_eq!(nv12.len(), 4 * 4 * 3 / 2);
        assert!((230..=240).contains(&nv12[0]));
        assert!((124..=132).contains(&nv12[16]));
        assert!((124..=132).contains(&nv12[17]));
    }
}
