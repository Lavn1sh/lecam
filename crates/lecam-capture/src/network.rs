//! Network camera capture backend (HTTP-MJPEG, RTSP, SRT) powered by GStreamer `appsink`.

#[cfg(target_os = "linux")]
use std::sync::OnceLock;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
#[cfg(target_os = "linux")]
use gstreamer as gst;
#[cfg(target_os = "linux")]
use gstreamer::prelude::*;
#[cfg(target_os = "linux")]
use gstreamer_app as gst_app;
use lecam_core::{
    BackendKind, ColorInfo, ControlDesc, DeviceInfo, FormatCaps, Fraction, Frame, FrameFormat,
    FramePool, NetworkCameraSpec, NetworkScheme, PixelFormat, SizeCaps,
    validate_network_stream_url,
};

use crate::{CaptureDevice, CaptureEvent, FrameSink, StreamHandle};

#[cfg(target_os = "linux")]
static GST_INIT: OnceLock<Result<(), String>> = OnceLock::new();

#[cfg(target_os = "linux")]
fn ensure_gst_init() -> Result<()> {
    match GST_INIT.get_or_init(|| gst::init().map_err(|e| e.to_string())) {
        Ok(()) => Ok(()),
        Err(msg) => Err(anyhow!("GStreamer init failed: {msg}")),
    }
}

/// Fast zero-decode JPEG header dimension reader (parses SOF0/SOF1/SOF2 markers).
pub fn parse_jpeg_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 3 < data.len() {
        while i < data.len() && data[i] != 0xFF {
            i += 1;
        }
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            break;
        }
        let marker = data[i];
        i += 1;
        // Standalone markers without payload length
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            continue;
        }
        if i + 2 > data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > data.len() {
            break;
        }
        // SOF0..SOF3, SOF5..SOF7, SOF9..SOF11, SOF13..SOF15
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof && seg_len >= 7 {
            let h = u16::from_be_bytes([data[i + 3], data[i + 4]]) as u32;
            let w = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            if w > 0 && h > 0 {
                return Some((w, h));
            }
        }
        i += seg_len;
    }
    None
}

pub fn device_info_for_network(spec: &NetworkCameraSpec) -> DeviceInfo {
    let scheme_name = match validate_network_stream_url(&spec.url) {
        Ok(NetworkScheme::HttpMjpeg) => "http-mjpeg",
        Ok(NetworkScheme::Rtsp) => "rtsp",
        Ok(NetworkScheme::Srt) => "srt",
        Err(_) => "network",
    };
    DeviceInfo {
        id: spec.device_id(),
        path: spec.url.clone(),
        name: spec.name.clone(),
        driver: format!("gstreamer-{scheme_name}"),
        bus_info: spec.url.clone(),
        driver_version: env!("CARGO_PKG_VERSION").to_owned(),
        capabilities: vec!["VIDEO_CAPTURE".to_owned(), "NETWORK_STREAM".to_owned()],
        usb_vendor_id: None,
        usb_product_id: None,
        serial: None,
        media_node: None,
        backend: BackendKind::Network,
        is_loopback: false,
    }
}

pub struct NetworkCameraDevice {
    spec: NetworkCameraSpec,
    info: DeviceInfo,
    pool: FramePool,
}

impl NetworkCameraDevice {
    pub fn new(spec: NetworkCameraSpec) -> Self {
        let info = device_info_for_network(&spec);
        Self {
            spec,
            info,
            pool: FramePool::new(4),
        }
    }
}

#[cfg(target_os = "linux")]
fn gst_quote(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// Builds a GStreamer launch pipeline string for a validated network stream URL.
#[cfg(target_os = "linux")]
pub fn build_network_pipeline_desc(
    url: &str,
    scheme: NetworkScheme,
    http_fallback_decode: bool,
) -> Result<String> {
    let q = gst_quote(url.trim());
    match scheme {
        NetworkScheme::HttpMjpeg if !http_fallback_decode => {
            if gst::ElementFactory::find("souphttpsrc").is_none() {
                bail!(
                    "GStreamer plugin `souphttpsrc` (gst-plugins-good) is required for HTTP streams"
                );
            }
            if gst::ElementFactory::find("multipartdemux").is_none() {
                bail!(
                    "GStreamer plugin `multipartdemux` (gst-plugins-good) is required for HTTP-MJPEG streams"
                );
            }
            Ok(format!(
                "souphttpsrc location={q} is-live=true do-timestamp=true timeout=8 blocksize=65536 ! multipartdemux ! image/jpeg ! appsink name=sink sync=false max-buffers=1 drop=true enable-last-sample=false"
            ))
        }
        NetworkScheme::HttpMjpeg => Ok(format!(
            "uridecodebin uri={q} ! videoconvert ! video/x-raw,format=NV12 ! appsink name=sink sync=false max-buffers=1 drop=true enable-last-sample=false"
        )),
        NetworkScheme::Rtsp => {
            if gst::ElementFactory::find("rtspsrc").is_none() {
                bail!("GStreamer plugin `rtspsrc` (gst-plugins-good) is required for RTSP streams");
            }
            Ok(format!(
                "rtspsrc location={q} latency=25 drop-on-latency=true ! decodebin ! videoconvert ! video/x-raw,format=NV12 ! appsink name=sink sync=false max-buffers=1 drop=true enable-last-sample=false"
            ))
        }
        NetworkScheme::Srt => {
            if gst::ElementFactory::find("srtsrc").is_none() {
                bail!(
                    "GStreamer plugin `srtsrc` (gst-plugins-bad / srt) is not installed on this system"
                );
            }
            Ok(format!(
                "srtsrc uri={q} latency=25 ! tsdemux ! decodebin ! videoconvert ! video/x-raw,format=NV12 ! appsink name=sink sync=false max-buffers=1 drop=true enable-last-sample=false"
            ))
        }
    }
}

impl CaptureDevice for NetworkCameraDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn formats(&self) -> Result<Vec<FormatCaps>> {
        let fourcc = match validate_network_stream_url(&self.spec.url) {
            Ok(NetworkScheme::HttpMjpeg) => PixelFormat::Mjpeg,
            _ => PixelFormat::Nv12,
        };
        Ok(vec![FormatCaps {
            fourcc,
            description: format!("{} (stream native)", self.info.driver),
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
        bail!("network stream device has no hardware control {id}")
    }

    fn set_control(&self, id: u32, _value: i64) -> Result<i64> {
        bail!("network stream device has no hardware control {id}")
    }

    #[cfg(target_os = "linux")]
    fn start(&mut self, fmt: &FrameFormat, sink: FrameSink) -> Result<StreamHandle> {
        ensure_gst_init()?;
        let scheme = validate_network_stream_url(&self.spec.url)
            .map_err(|e| anyhow!("Invalid stream URL: {e}"))?;
        // Validate required GStreamer elements synchronously so errors surface immediately.
        let _ = build_network_pipeline_desc(&self.spec.url, scheme, false)?;

        let url = self.spec.url.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let pool = self.pool.clone();
        let negotiated = *fmt;

        let join = thread::Builder::new()
            .name("lecam-net-capture".to_owned())
            .spawn(move || {
                run_network_capture_loop(url, scheme, stop_worker, pool, sink);
            })
            .context("failed spawning network capture thread")?;

        Ok(StreamHandle::new(
            negotiated,
            move || {
                stop.store(true, Ordering::Release);
            },
            join,
        ))
    }

    #[cfg(not(target_os = "linux"))]
    fn start(&mut self, fmt: &FrameFormat, sink: FrameSink) -> Result<StreamHandle> {
        let scheme = validate_network_stream_url(&self.spec.url)
            .map_err(|e| anyhow!("Invalid stream URL: {e}"))?;
        if scheme != NetworkScheme::HttpMjpeg || self.spec.url.starts_with("https://") {
            bail!(
                "Plain HTTP MJPEG streams (e.g. IP Webcam / DroidCam `http://.../video`) are supported natively on {}. Use Phone Link (QR/USB) for encrypted mobile streaming.",
                std::env::consts::OS
            );
        }
        let url = self.spec.url.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let pool = self.pool.clone();
        let negotiated = *fmt;

        let join = thread::Builder::new()
            .name("lecam-http-mjpeg".to_owned())
            .spawn(move || {
                run_pure_rust_http_mjpeg_loop(url, stop_worker, pool, sink);
            })
            .context("failed spawning HTTP MJPEG capture thread")?;

        Ok(StreamHandle::new(
            negotiated,
            move || stop.store(true, Ordering::Release),
            join,
        ))
    }
}

#[cfg(target_os = "linux")]
fn run_network_capture_loop(
    url: String,
    scheme: NetworkScheme,
    stop: Arc<AtomicBool>,
    pool: FramePool,
    sink: FrameSink,
) {
    let mut seq = 0u64;
    let mut backoff_ms = 1000u64;
    let mut http_fallback_decode = false;
    let mut reported_error = false;

    while !stop.load(Ordering::Acquire) {
        let desc = match build_network_pipeline_desc(&url, scheme, http_fallback_decode) {
            Ok(d) => d,
            Err(err) => {
                sink(CaptureEvent::Error(err.to_string()));
                return;
            }
        };

        let pipeline = match gst::parse::launch(&desc)
            .ok()
            .and_then(|e| e.downcast::<gst::Pipeline>().ok())
        {
            Some(p) => p,
            None => {
                sink(CaptureEvent::Error(format!(
                    "Failed constructing GStreamer pipeline for {url}"
                )));
                sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                backoff_ms = (backoff_ms * 2).min(5000);
                continue;
            }
        };

        let Some(appsink) = pipeline
            .by_name("sink")
            .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
        else {
            sink(CaptureEvent::Error(
                "Internal error: missing appsink in network pipeline".to_owned(),
            ));
            return;
        };

        if let Err(err) = pipeline.set_state(gst::State::Playing) {
            tracing::warn!("Network pipeline failed to start ({url}): {err:?}");
            let _ = pipeline.set_state(gst::State::Null);
            sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
            backoff_ms = (backoff_ms * 2).min(5000);
            continue;
        }

        let bus = pipeline.bus();
        let mut received_any_this_attempt = false;
        let mut last_frame_at = Instant::now();

        while !stop.load(Ordering::Acquire) {
            if let Some(sample) = appsink.try_pull_sample(Some(gst::ClockTime::from_mseconds(200)))
            {
                if let Some(frame) = sample_to_frame(&sample, &pool, seq) {
                    seq = seq.wrapping_add(1);
                    last_frame_at = Instant::now();
                    if !received_any_this_attempt {
                        received_any_this_attempt = true;
                        backoff_ms = 1000;
                        reported_error = false;
                    }
                    sink(CaptureEvent::Frame(frame));
                }
                continue;
            }

            // Watchdog: if an active stream stalls for >6s without EOS/error, reconnect cleanly
            if received_any_this_attempt && last_frame_at.elapsed() >= Duration::from_secs(6) {
                tracing::warn!("Network stream stalled for 6s ({url}) — reconnecting");
                break;
            }

            if let Some(bus) = &bus
                && let Some(msg) = bus.pop_filtered(&[
                    gst::MessageType::Error,
                    gst::MessageType::Eos,
                    gst::MessageType::StateChanged,
                ])
            {
                match msg.view() {
                    gst::MessageView::Error(err) => {
                        let detail = err.error().to_string();
                        tracing::warn!("Network stream error ({url}): {detail}");
                        if scheme == NetworkScheme::HttpMjpeg
                            && !http_fallback_decode
                            && !received_any_this_attempt
                        {
                            // Retry HTTP stream via uridecodebin (supports non-multipart HTTP video)
                            http_fallback_decode = true;
                        } else if !reported_error {
                            sink(CaptureEvent::Error(format!(
                                "Stream disconnected ({detail}) — reconnecting…"
                            )));
                            reported_error = true;
                        }
                        break;
                    }
                    gst::MessageView::Eos(_) => {
                        tracing::info!("Network stream reached EOS ({url}) — reconnecting");
                        break;
                    }
                    _ => {}
                }
            }
        }

        let _ = pipeline.set_state(gst::State::Null);
        if stop.load(Ordering::Acquire) {
            break;
        }
        sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
        backoff_ms = (backoff_ms * 2).min(5000);
    }
}

fn sleep_interruptible(stop: &AtomicBool, dur: Duration) {
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline && !stop.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(50));
    }
}

/// Parses `http://host[:port]/path` into `(host_port, path_and_query)` for pure-Rust MJPEG streaming.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn parse_http_host_and_path(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return None;
    }
    let host_port = if authority.contains(':') {
        authority.to_owned()
    } else {
        format!("{authority}:80")
    };
    Some((host_port, path.to_owned()))
}

/// Extracts complete JPEG frames (`0xFF 0xD8` .. `0xFF 0xD9`) from a streaming multipart MJPEG buffer.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn extract_next_jpeg_frame(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    let soi = buf.windows(2).position(|w| w == [0xFF, 0xD8])?;
    if soi > 0 {
        buf.drain(..soi);
    }
    let eoi_rel = buf[2..].windows(2).position(|w| w == [0xFF, 0xD9])?;
    let end = 2 + eoi_rel + 2;
    let frame = buf[..end].to_vec();
    buf.drain(..end);
    Some(frame)
}

#[cfg(not(target_os = "linux"))]
fn run_pure_rust_http_mjpeg_loop(
    url: String,
    stop: Arc<AtomicBool>,
    pool: FramePool,
    sink: FrameSink,
) {
    use std::{
        io::{Read, Write},
        net::TcpStream,
    };

    let Some((host_port, path)) = parse_http_host_and_path(&url) else {
        sink(CaptureEvent::Error(format!(
            "Invalid HTTP MJPEG URL: {url}"
        )));
        return;
    };

    let mut seq = 0u64;
    let mut backoff_ms = 1000u64;
    let mut reported_error = false;

    while !stop.load(Ordering::Acquire) {
        let mut stream = match TcpStream::connect(&host_port) {
            Ok(s) => s,
            Err(err) => {
                if !reported_error {
                    sink(CaptureEvent::Error(format!(
                        "Could not connect to {host_port} ({err}) — retrying…"
                    )));
                    reported_error = true;
                }
                sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                backoff_ms = (backoff_ms * 2).min(5000);
                continue;
            }
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {host_port}\r\nUser-Agent: LeCam\r\nConnection: keep-alive\r\n\r\n"
        );
        if stream.write_all(req.as_bytes()).is_err() {
            sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
            continue;
        }

        let mut acc = Vec::<u8>::with_capacity(256 * 1024);
        let mut chunk = [0u8; 16 * 1024];
        while !stop.load(Ordering::Acquire) {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    acc.extend_from_slice(&chunk[..n]);
                    if acc.len() > 8 * 1024 * 1024 {
                        acc.clear();
                    }
                    while let Some(jpeg) = extract_next_jpeg_frame(&mut acc) {
                        let (w, h) = parse_jpeg_dimensions(&jpeg).unwrap_or((1280, 720));
                        let data = pool.acquire_from_slice(&jpeg);
                        seq = seq.wrapping_add(1);
                        backoff_ms = 1000;
                        reported_error = false;
                        sink(CaptureEvent::Frame(Frame {
                            format: FrameFormat {
                                fourcc: PixelFormat::Mjpeg,
                                width: w,
                                height: h,
                                interval: Fraction::from_fps(30),
                                colorspace: ColorInfo::default(),
                            },
                            data,
                            ts: crate::monotonic_now(),
                            seq,
                        }));
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
            }
        }

        if stop.load(Ordering::Acquire) {
            break;
        }
        sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
        backoff_ms = (backoff_ms * 2).min(5000);
    }
}

#[cfg(target_os = "linux")]
fn sample_to_frame(sample: &gst::Sample, pool: &FramePool, seq: u64) -> Option<Frame> {
    let buf = sample.buffer()?;
    let map = buf.map_readable().ok()?;
    let bytes = map.as_slice();
    if bytes.is_empty() {
        return None;
    }

    let caps = sample.caps()?;
    let s = caps.structure(0)?;
    let name = s.name().as_str();

    let (fourcc, width, height) = if name == "image/jpeg" {
        let (w, h) = parse_jpeg_dimensions(bytes).unwrap_or_else(|| {
            let cw = s.get::<i32>("width").ok().unwrap_or(1280).max(2) as u32;
            let ch = s.get::<i32>("height").ok().unwrap_or(720).max(2) as u32;
            (cw, ch)
        });
        (PixelFormat::Mjpeg, w, h)
    } else {
        let w = s.get::<i32>("width").ok()?.max(2) as u32;
        let h = s.get::<i32>("height").ok()?.max(2) as u32;
        let fmt_str = s.get::<&str>("format").ok().unwrap_or("NV12");
        let pf = match fmt_str {
            "NV12" => PixelFormat::Nv12,
            "YUY2" => PixelFormat::Yuyv,
            "I420" => PixelFormat::Yu12,
            _ => PixelFormat::Nv12,
        };
        (pf, w, h)
    };

    let data = pool.acquire_from_slice(bytes);
    let ts = monotonic_now();
    let frame_format = FrameFormat {
        fourcc,
        width,
        height,
        interval: Fraction::from_fps(30),
        colorspace: ColorInfo::default(),
    };

    Some(Frame {
        data,
        format: frame_format,
        ts,
        seq,
    })
}

pub(crate) fn monotonic_now() -> Duration {
    crate::monotonic_now()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sof0_jpeg_dimensions() {
        // Minimal valid SOI + SOF0 marker declaring 1280x720
        let jpeg = [
            0xFF, 0xD8, // SOI
            0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, // APP0 dummy
            0xFF, 0xC0, 0x00, 0x0B, 0x08, // SOF0, len=11, precision=8
            0x02, 0xD0, // height = 720
            0x05, 0x00, // width = 1280
            0x03, 0x01, 0x11, 0x00, // components
            0xFF, 0xD9, // EOI
        ];
        assert_eq!(parse_jpeg_dimensions(&jpeg), Some((1280, 720)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn builds_valid_http_and_rtsp_pipelines() {
        ensure_gst_init().expect("gst init");
        let http = build_network_pipeline_desc(
            "http://192.168.1.50:8080/video",
            NetworkScheme::HttpMjpeg,
            false,
        )
        .expect("http pipeline");
        assert!(http.contains("souphttpsrc"));
        assert!(http.contains("multipartdemux"));

        let rtsp = build_network_pipeline_desc(
            "rtsp://192.168.1.50:8554/live",
            NetworkScheme::Rtsp,
            false,
        )
        .expect("rtsp pipeline");
        assert!(rtsp.contains("rtspsrc"));
        assert!(rtsp.contains("latency=25"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sample_to_frame_extracts_nv12_from_gst_videotestsrc() {
        ensure_gst_init().expect("gst init");
        let pipeline = gst::parse::launch(
            "videotestsrc num-buffers=2 ! video/x-raw,format=NV12,width=320,height=240 ! appsink name=sink sync=false",
        )
        .expect("parse pipeline")
        .downcast::<gst::Pipeline>()
        .expect("pipeline");
        let appsink = pipeline
            .by_name("sink")
            .unwrap()
            .downcast::<gst_app::AppSink>()
            .unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let sample = appsink
            .try_pull_sample(Some(gst::ClockTime::from_seconds(3)))
            .expect("pull sample");
        let pool = FramePool::new(2);
        let frame = sample_to_frame(&sample, &pool, 1).expect("convert frame");
        let _ = pipeline.set_state(gst::State::Null);

        assert_eq!(frame.format.fourcc, PixelFormat::Nv12);
        assert_eq!((frame.format.width, frame.format.height), (320, 240));
        assert_eq!(frame.data.len(), 320 * 240 * 3 / 2);
    }

    #[test]
    fn pure_rust_mjpeg_url_and_frame_extraction_work() {
        assert_eq!(
            parse_http_host_and_path("http://192.168.1.42:8080/video?fps=30"),
            Some(("192.168.1.42:8080".to_owned(), "/video?fps=30".to_owned()))
        );
        assert_eq!(
            parse_http_host_and_path("http://cam.local"),
            Some(("cam.local:80".to_owned(), "/".to_owned()))
        );

        let mut buf = b"--boundary\r\nContent-Type: image/jpeg\r\n\r\n".to_vec();
        buf.extend_from_slice(&[0xFF, 0xD8, 0xAA, 0xBB, 0xFF, 0xD9]);
        buf.extend_from_slice(b"\r\n--boundary\r\n");
        let frame = extract_next_jpeg_frame(&mut buf).expect("jpeg frame");
        assert_eq!(frame, vec![0xFF, 0xD8, 0xAA, 0xBB, 0xFF, 0xD9]);
        assert!(extract_next_jpeg_frame(&mut buf).is_none());
    }
}
