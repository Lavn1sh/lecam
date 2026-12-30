//! Cross-platform network camera pull backend (HTTP/HTTPS MJPEG, RTSP, SRT):
//! - **Linux**: GStreamer (`souphttpsrc`/`multipartdemux`, `rtspsrc`, `srtsrc`, `uridecodebin`).
//! - **Windows & macOS**: Pure-Rust zero-dependency HTTP/HTTPS MJPEG client (full HTTP/1.1
//!   header + redirect + Basic Auth + `Transfer-Encoding: chunked` + `multipart/x-mixed-replace`
//!   `Content-Length`/boundary + single-JPEG snapshot polling + EXIF-safe JPEG scanner) and
//!   pure-Rust RTSP-over-TCP interleaved RTP H.264 client backed by native OS hardware decoders
//!   (Windows Media Foundation H.264 MFT / macOS VideoToolbox).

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
use base64::Engine as _;
#[cfg(target_os = "linux")]
use gstreamer as gst;
#[cfg(target_os = "linux")]
use gstreamer::prelude::*;
#[cfg(target_os = "linux")]
use gstreamer_app as gst_app;
use lecam_core::{
    BackendKind, ControlDesc, DeviceInfo, FormatCaps, Fraction, FrameFormat, FramePool,
    NetworkCameraSpec, NetworkScheme, PixelFormat, SizeCaps, validate_network_stream_url,
};
#[cfg(target_os = "linux")]
use lecam_core::{ColorInfo, Frame};

#[cfg(any(target_os = "linux", test))]
use crate::CaptureEvent;
use crate::{CaptureDevice, FrameSink, StreamHandle};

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
    let driver_prefix = if cfg!(target_os = "linux") {
        "gstreamer"
    } else {
        "native"
    };
    DeviceInfo {
        id: spec.device_id(),
        path: spec.url.clone(),
        name: spec.name.clone(),
        driver: format!("{driver_prefix}-{scheme_name}"),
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
        let url = self.spec.url.trim().to_owned();

        match scheme {
            NetworkScheme::HttpMjpeg => {
                if parse_network_url(&url).is_none() {
                    bail!("Invalid HTTP/HTTPS camera URL: {url}");
                }
                let stop = Arc::new(AtomicBool::new(false));
                let stop_worker = Arc::clone(&stop);
                let pool = self.pool.clone();
                let negotiated = *fmt;

                let join = thread::Builder::new()
                    .name("lecam-http-mjpeg".to_owned())
                    .spawn(move || {
                        run_native_http_mjpeg_loop(url, stop_worker, pool, sink);
                    })
                    .context("failed spawning HTTP MJPEG capture thread")?;

                Ok(StreamHandle::new(
                    negotiated,
                    move || stop.store(true, Ordering::Release),
                    join,
                ))
            }
            NetworkScheme::Rtsp => {
                if parse_network_url(&url).is_none() {
                    bail!("Invalid RTSP camera URL: {url}");
                }
                let stop = Arc::new(AtomicBool::new(false));
                let stop_worker = Arc::clone(&stop);
                let pool = self.pool.clone();
                let negotiated = *fmt;

                let join = thread::Builder::new()
                    .name("lecam-rtsp-pull".to_owned())
                    .spawn(move || {
                        run_native_rtsp_loop(url, stop_worker, pool, sink);
                    })
                    .context("failed spawning RTSP capture thread")?;

                Ok(StreamHandle::new(
                    negotiated,
                    move || stop.store(true, Ordering::Release),
                    join,
                ))
            }
            NetworkScheme::Srt => {
                bail!(
                    "SRT pull streams are not supported natively on {} — use HTTP/HTTPS MJPEG, RTSP, or Larix / RTMP ingest instead.",
                    std::env::consts::OS
                );
            }
        }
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

// ---------------------------------------------------------------------------
// Pure-Rust HTTP/HTTPS MJPEG & RTSP-over-TCP parsers (compiled & tested on all OSes)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) struct ParsedNetUrl {
    pub scheme: String,
    pub tls: bool,
    pub auth: Option<(String, String)>,
    pub host: String,
    pub port: u16,
    pub path: String,
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
impl ParsedNetUrl {
    pub fn connect_addr(&self) -> String {
        if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub fn host_header(&self) -> String {
        let default_port = match self.scheme.as_str() {
            "http" => 80,
            "https" => 443,
            "rtsp" => 554,
            "rtsps" => 322,
            _ => 80,
        };
        if self.port == default_port {
            self.host.clone()
        } else {
            self.connect_addr()
        }
    }

    pub fn basic_auth_header(&self) -> Option<String> {
        let (user, pass) = self.auth.as_ref()?;
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        Some(format!("Basic {token}"))
    }

    pub fn url_without_auth(&self) -> String {
        format!("{}://{}{}", self.scheme, self.host_header(), self.path)
    }

    pub fn resolve_redirect(&self, location: &str) -> Option<String> {
        let loc = location.trim();
        if loc.is_empty() {
            return None;
        }
        let low = loc.to_ascii_lowercase();
        if low.starts_with("http://") || low.starts_with("https://") {
            return Some(loc.to_owned());
        }
        let auth_prefix = match &self.auth {
            Some((u, p)) => format!("{u}:{p}@"),
            None => String::new(),
        };
        if let Some(rest) = loc.strip_prefix("//") {
            return Some(format!("{}:{rest}", self.scheme));
        }
        if loc.starts_with('/') {
            return Some(format!(
                "{}://{}{}{}",
                self.scheme,
                auth_prefix,
                self.host_header(),
                loc
            ));
        }
        Some(format!(
            "{}://{}{}/{}",
            self.scheme,
            auth_prefix,
            self.host_header(),
            loc
        ))
    }
}

/// Parses `http(s)://[user[:pass]@]host[:port][/path]` or `rtsp(s)://...`.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn parse_network_url(url: &str) -> Option<ParsedNetUrl> {
    let trimmed = url.trim();
    let sep = trimmed.find("://")?;
    let scheme = trimmed[..sep].to_ascii_lowercase();
    let (tls, default_port) = match scheme.as_str() {
        "http" => (false, 80u16),
        "https" => (true, 443u16),
        "rtsp" => (false, 554u16),
        "rtsps" => (true, 322u16),
        _ => return None,
    };
    let rest = &trimmed[sep + 3..];
    let (authority_raw, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_owned()),
        None => (rest, "/".to_owned()),
    };
    if authority_raw.is_empty() {
        return None;
    }

    // Optional `user[:pass]@`
    let (auth, hostport) = match authority_raw.rfind('@') {
        Some(at) => {
            let creds = &authority_raw[..at];
            let (u, p) = match creds.find(':') {
                Some(c) => (creds[..c].to_owned(), creds[c + 1..].to_owned()),
                None => (creds.to_owned(), String::new()),
            };
            (Some((u, p)), &authority_raw[at + 1..])
        }
        None => (None, authority_raw),
    };
    if hostport.is_empty() {
        return None;
    }

    // Support IPv6 `[::1]:8080` as well as `192.168.1.42:8080` or `cam.local`
    let (host, port) = if let Some(after_bracket) = hostport.strip_prefix('[') {
        let close = after_bracket.find(']')?;
        let h = &after_bracket[..close];
        let rem = &after_bracket[close + 1..];
        let p = if let Some(port_str) = rem.strip_prefix(':') {
            port_str.parse::<u16>().ok()?
        } else if rem.is_empty() {
            default_port
        } else {
            return None;
        };
        (h.to_owned(), p)
    } else if let Some(colon) = hostport.rfind(':') {
        let h = &hostport[..colon];
        let p = hostport[colon + 1..].parse::<u16>().ok()?;
        (h.to_owned(), p)
    } else {
        (hostport.to_owned(), default_port)
    };
    if host.is_empty() {
        return None;
    }

    Some(ParsedNetUrl {
        scheme,
        tls,
        auth,
        host,
        port,
        path,
    })
}

/// Legacy helper kept for unit tests: parses `http://host[:port]/path`.
#[cfg(test)]
pub(crate) fn parse_http_host_and_path(url: &str) -> Option<(String, String)> {
    let parsed = parse_network_url(url)?;
    if parsed.scheme != "http" {
        return None;
    }
    Some((parsed.connect_addr(), parsed.path))
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) enum HttpBodyMode {
    Multipart { boundary: String },
    SingleJpeg { content_length: Option<usize> },
    RawStream,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) struct HttpResponseHead {
    pub status: u16,
    pub chunked: bool,
    pub location: Option<String>,
    pub mode: HttpBodyMode,
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn parse_http_response_head(raw: &[u8]) -> Option<HttpResponseHead> {
    let text = std::str::from_utf8(raw).ok()?;
    let mut lines = text.lines();
    let status_line = lines.next()?.trim();
    let status = status_line.split_whitespace().nth(1)?.parse::<u16>().ok()?;

    let mut chunked = false;
    let mut location = None;
    let mut content_type = String::new();
    let mut content_length: Option<usize> = None;

    for line in lines {
        let Some((name, val)) = line.split_once(':') else {
            continue;
        };
        let key = name.trim().to_ascii_lowercase();
        let v = val.trim();
        match key.as_str() {
            "transfer-encoding" => {
                if v.to_ascii_lowercase().contains("chunked") {
                    chunked = true;
                }
            }
            "location" => {
                location = Some(v.to_owned());
            }
            "content-type" => {
                content_type = v.to_owned();
            }
            "content-length" => {
                content_length = v.parse::<usize>().ok();
            }
            _ => {}
        }
    }

    let ct_lower = content_type.to_ascii_lowercase();
    let mode = if ct_lower.contains("multipart/") {
        if let Some(boundary) = extract_multipart_boundary(&content_type) {
            HttpBodyMode::Multipart { boundary }
        } else {
            HttpBodyMode::RawStream
        }
    } else if ct_lower.contains("image/jpeg") || ct_lower.contains("image/jpg") {
        HttpBodyMode::SingleJpeg { content_length }
    } else {
        HttpBodyMode::RawStream
    };

    Some(HttpResponseHead {
        status,
        chunked,
        location,
        mode,
    })
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
fn extract_multipart_boundary(content_type: &str) -> Option<String> {
    for part in content_type.split(';').skip(1) {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("boundary")
        {
            let unquoted = v.trim().trim_matches('"').trim_matches('\'');
            let clean = unquoted.trim_start_matches("--");
            if !clean.is_empty() {
                return Some(clean.to_owned());
            }
        }
    }
    None
}

/// Incremental HTTP/1.1 `Transfer-Encoding: chunked` body decoder so IP cameras sending
/// chunked MJPEG streams (e.g. IP Webcam Android / DroidCam) never inject `<hex>\r\n`
/// headers into JPEG frames.
#[derive(Debug, Default)]
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) struct ChunkedBodyDecoder {
    raw: Vec<u8>,
    state: ChunkDecodeState,
    pub finished: bool,
}

#[derive(Debug, Default)]
#[cfg_attr(target_os = "linux", allow(dead_code))]
enum ChunkDecodeState {
    #[default]
    Size,
    Data(usize),
    TrailingCrlf,
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
impl ChunkedBodyDecoder {
    pub fn push(&mut self, bytes: &[u8], out: &mut Vec<u8>) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        self.raw.extend_from_slice(bytes);
        loop {
            match self.state {
                ChunkDecodeState::Size => {
                    let Some(eol) = find_bytes(&self.raw, b"\r\n") else {
                        if self.raw.len() > 8192 {
                            bail!("Malformed HTTP chunk size line");
                        }
                        break;
                    };
                    let line = std::str::from_utf8(&self.raw[..eol])
                        .map_err(|_| anyhow!("Non-UTF8 HTTP chunk size"))?;
                    let hex_part = line.split(';').next().unwrap_or("").trim();
                    let chunk_len = usize::from_str_radix(hex_part, 16)
                        .map_err(|_| anyhow!("Invalid HTTP chunk size `{hex_part}`"))?;
                    self.raw.drain(..eol + 2);
                    if chunk_len == 0 {
                        self.finished = true;
                        self.raw.clear();
                        break;
                    }
                    self.state = ChunkDecodeState::Data(chunk_len);
                }
                ChunkDecodeState::Data(rem) => {
                    if self.raw.is_empty() {
                        break;
                    }
                    let take = rem.min(self.raw.len());
                    out.extend_from_slice(&self.raw[..take]);
                    self.raw.drain(..take);
                    if take == rem {
                        self.state = ChunkDecodeState::TrailingCrlf;
                    } else {
                        self.state = ChunkDecodeState::Data(rem - take);
                    }
                }
                ChunkDecodeState::TrailingCrlf => {
                    if self.raw.len() < 2 {
                        break;
                    }
                    if &self.raw[..2] == b"\r\n" {
                        self.raw.drain(..2);
                    } else if self.raw[0] == b'\n' {
                        self.raw.drain(..1);
                    }
                    self.state = ChunkDecodeState::Size;
                }
            }
        }
        Ok(())
    }
}

/// Streaming `multipart/x-mixed-replace` parser that honors per-part `Content-Length`
/// (fast and 100% immune to embedded EXIF thumbnails!) and cleanly falls back to
/// `--<boundary>` framing when `Content-Length` is omitted.
#[derive(Debug)]
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) struct MultipartMjpegParser {
    marker: Vec<u8>,
    buf: Vec<u8>,
    state: MultipartState,
}

#[derive(Debug)]
#[cfg_attr(target_os = "linux", allow(dead_code))]
enum MultipartState {
    SeekBoundary,
    ReadPartHeaders,
    ReadExactBody(usize),
    ReadUntilBoundary,
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
impl MultipartMjpegParser {
    pub fn new(boundary: &str) -> Self {
        let clean = boundary.trim().trim_start_matches("--");
        let mut marker = Vec::with_capacity(clean.len() + 2);
        marker.extend_from_slice(b"--");
        marker.extend_from_slice(clean.as_bytes());
        Self {
            marker,
            buf: Vec::with_capacity(256 * 1024),
            state: MultipartState::SeekBoundary,
        }
    }

    pub fn push_and_extract(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(data);
        if self.buf.len() > 16 * 1024 * 1024 {
            self.buf.clear();
            self.state = MultipartState::SeekBoundary;
            return Vec::new();
        }
        let mut frames = Vec::new();
        loop {
            match self.state {
                MultipartState::SeekBoundary => {
                    let Some(pos) = find_bytes(&self.buf, &self.marker) else {
                        // Keep a tail in case the boundary straddles read boundaries
                        let keep = self.marker.len().saturating_add(4);
                        if self.buf.len() > keep {
                            let drop_len = self.buf.len() - keep;
                            self.buf.drain(..drop_len);
                        }
                        break;
                    };
                    let after_marker = pos + self.marker.len();
                    // Wait for newline after boundary line
                    let Some(nl_rel) = self.buf[after_marker..].iter().position(|&b| b == b'\n')
                    else {
                        if pos > 0 {
                            self.buf.drain(..pos);
                        }
                        break;
                    };
                    self.buf.drain(..after_marker + nl_rel + 1);
                    self.state = MultipartState::ReadPartHeaders;
                }
                MultipartState::ReadPartHeaders => {
                    let hdr_end = find_bytes(&self.buf, b"\r\n\r\n")
                        .map(|p| (p, 4usize))
                        .or_else(|| find_bytes(&self.buf, b"\n\n").map(|p| (p, 2usize)));
                    let Some((end, sep_len)) = hdr_end else {
                        if self.buf.len() > 16_384 {
                            self.buf.clear();
                            self.state = MultipartState::SeekBoundary;
                        }
                        break;
                    };
                    let mut content_len: Option<usize> = None;
                    if let Ok(hdr_str) = std::str::from_utf8(&self.buf[..end]) {
                        for line in hdr_str.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                                && let Ok(n) = v.trim().parse::<usize>()
                                && n > 0
                                && n <= 12 * 1024 * 1024
                            {
                                content_len = Some(n);
                            }
                        }
                    }
                    self.buf.drain(..end + sep_len);
                    self.state = match content_len {
                        Some(n) => MultipartState::ReadExactBody(n),
                        None => MultipartState::ReadUntilBoundary,
                    };
                }
                MultipartState::ReadExactBody(n) => {
                    if self.buf.len() < n {
                        break;
                    }
                    let payload = self.buf[..n].to_vec();
                    self.buf.drain(..n);
                    if let Some(jpeg) = trim_to_jpeg(payload) {
                        frames.push(jpeg);
                    }
                    self.state = MultipartState::SeekBoundary;
                }
                MultipartState::ReadUntilBoundary => {
                    let Some(pos) = find_bytes(&self.buf, &self.marker) else {
                        break;
                    };
                    let payload = self.buf[..pos].to_vec();
                    self.buf.drain(..pos);
                    if let Some(jpeg) = trim_to_jpeg(payload) {
                        frames.push(jpeg);
                    }
                    self.state = MultipartState::SeekBoundary;
                }
            }
        }
        frames
    }
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
fn trim_to_jpeg(mut data: Vec<u8>) -> Option<Vec<u8>> {
    let soi = find_bytes(&data, &[0xFF, 0xD8])?;
    if soi > 0 {
        data.drain(..soi);
    }
    while matches!(data.last(), Some(b'\r' | b'\n')) {
        data.pop();
    }
    if data.len() >= 4 && data[0] == 0xFF && data[1] == 0xD8 {
        Some(data)
    } else {
        None
    }
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Extracts complete JPEG frames (`0xFF 0xD8` .. `0xFF 0xD9`) from a streaming MJPEG buffer.
///
/// Walks JPEG segment lengths (`APP0..APP15`, `DQT`, `DHT`, `SOF`, `COM`) before `SOS (0xFF 0xDA)`
/// so embedded APP1 EXIF thumbnails (which contain their own inner `0xFF 0xD8 .. 0xFF 0xD9`)
/// never prematurely truncate the camera frame.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn extract_next_jpeg_frame(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    let soi = buf.windows(2).position(|w| w == [0xFF, 0xD8])?;
    if soi > 0 {
        buf.drain(..soi);
    }
    if buf.len() < 4 {
        return None;
    }

    // Minimal synthetic payloads without standard marker framing after SOI
    if buf[2] != 0xFF {
        let eoi_rel = buf[2..].windows(2).position(|w| w == [0xFF, 0xD9])?;
        let end = 2 + eoi_rel + 2;
        let frame = buf[..end].to_vec();
        buf.drain(..end);
        return Some(frame);
    }

    let mut i = 2usize;
    let mut in_scan = false;

    while i < buf.len() {
        if !in_scan {
            // Skip fill 0xFF bytes before marker code
            if buf[i] != 0xFF {
                // Unexpected non-marker outside scan: fall back to EOI scan
                let eoi_rel = buf[i..].windows(2).position(|w| w == [0xFF, 0xD9])?;
                let end = i + eoi_rel + 2;
                let frame = buf[..end].to_vec();
                buf.drain(..end);
                return Some(frame);
            }
            while i < buf.len() && buf[i] == 0xFF {
                i += 1;
            }
            if i >= buf.len() {
                return None;
            }
            let marker = buf[i];
            i += 1;

            if marker == 0xD9 {
                let frame = buf[..i].to_vec();
                buf.drain(..i);
                return Some(frame);
            }
            if (0xD0..=0xD8).contains(&marker) || marker == 0x01 || marker == 0x00 {
                continue;
            }
            if i + 2 > buf.len() {
                return None;
            }
            let seg_len = u16::from_be_bytes([buf[i], buf[i + 1]]) as usize;
            if seg_len < 2 {
                // Corrupted segment length — drop this SOI so scanner can resync
                buf.drain(..2);
                return None;
            }
            if i + seg_len > buf.len() {
                return None;
            }
            i += seg_len;
            if marker == 0xDA {
                // Start of Scan: entropy-coded image data follows until next non-stuffed marker
                in_scan = true;
            }
        } else {
            // Scan entropy-coded bytes until a real marker (`0xFF` followed by non-`0x00` & non-RST)
            let ff_rel = buf[i..].iter().position(|&b| b == 0xFF)?;
            i += ff_rel;
            if i + 1 >= buf.len() {
                return None;
            }
            // Skip any repeated 0xFF padding bytes
            let mut next = i + 1;
            while next < buf.len() && buf[next] == 0xFF {
                next += 1;
            }
            if next >= buf.len() {
                return None;
            }
            let code = buf[next];
            if code == 0x00 || (0xD0..=0xD7).contains(&code) {
                // Byte-stuffed 0xFF or RSTn restart marker inside entropy stream
                i = next + 1;
                continue;
            }
            if code == 0xD9 {
                let end = next + 1;
                let frame = buf[..end].to_vec();
                buf.drain(..end);
                return Some(frame);
            }
            // Progressive JPEG / another marker segment — switch back to marker parser at `0xFF`
            i = next - 1;
            in_scan = false;
        }
    }

    None
}

// ---------------------------------------------------------------------------
// Pure-Rust SDP + RFC 6184 RTP/H.264 Depacketizer for RTSP-over-TCP
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) struct SdpVideoTrack {
    pub control: String,
    pub payload_type: u8,
    pub is_h264: bool,
    pub sprop_annex_b: Vec<u8>,
}

/// Parses an RTSP SDP description to locate the primary H.264 video track, control path,
/// RTP payload type, and optional `sprop-parameter-sets` SPS/PPS NALUs.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn parse_sdp_video_track(sdp: &str) -> Option<SdpVideoTrack> {
    let mut in_video = false;
    let mut control = String::new();
    let mut payload_type = 96u8;
    let mut is_h264 = false;
    let mut sprop_annex_b = Vec::new();

    for raw_line in sdp.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("m=") {
            in_video = rest.starts_with("video ");
            if in_video
                && let Some(pt_str) = rest.split_whitespace().nth(3)
                && let Ok(pt) = pt_str.parse::<u8>()
            {
                payload_type = pt;
            }
            continue;
        }
        if !in_video {
            continue;
        }
        if let Some(ctrl) = line.strip_prefix("a=control:") {
            control = ctrl.trim().to_owned();
        } else if let Some(rtpmap) = line.strip_prefix("a=rtpmap:") {
            let mut parts = rtpmap.split_whitespace();
            if let (Some(pt_s), Some(enc)) = (parts.next(), parts.next())
                && let Ok(pt) = pt_s.parse::<u8>()
                && enc.to_ascii_uppercase().starts_with("H264/")
            {
                payload_type = pt;
                is_h264 = true;
            }
        } else if let Some(fmtp) = line.strip_prefix("a=fmtp:") {
            for param in fmtp.split(';') {
                let p = param.trim();
                let p = p.split_once(' ').map_or(p, |(_, after)| after.trim());
                if let Some((k, v)) = p.split_once('=')
                    && k.trim().eq_ignore_ascii_case("sprop-parameter-sets")
                {
                    for b64 in v.trim().split(',') {
                        if let Ok(nalu) =
                            base64::engine::general_purpose::STANDARD.decode(b64.trim())
                            && !nalu.is_empty()
                        {
                            sprop_annex_b.extend_from_slice(&[0, 0, 0, 1]);
                            sprop_annex_b.extend_from_slice(&nalu);
                        }
                    }
                }
            }
        }
    }

    if !is_h264 {
        return None;
    }
    Some(SdpVideoTrack {
        control,
        payload_type,
        is_h264,
        sprop_annex_b,
    })
}

/// RFC 6184 RTP/H.264 depacketizer supporting Single NALU (1..=23), STAP-A (24), and FU-A (28).
#[derive(Debug, Default)]
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) struct RtpH264Depacketizer {
    expected_pt: u8,
    cached_sps_pps: Vec<u8>,
    fu_buf: Vec<u8>,
    fu_active: bool,
    au_buf: Vec<u8>,
    current_ts: Option<u32>,
    au_has_idr: bool,
    au_has_sps_pps: bool,
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
impl RtpH264Depacketizer {
    pub fn new(expected_pt: u8, initial_sprop_annex_b: Vec<u8>) -> Self {
        Self {
            expected_pt,
            cached_sps_pps: initial_sprop_annex_b,
            ..Default::default()
        }
    }

    /// Feeds one raw RTP packet and returns zero or more complete Annex-B access units.
    pub fn push_rtp_packet(&mut self, rtp: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if rtp.len() < 12 || (rtp[0] >> 6) != 2 {
            return out;
        }
        let has_padding = (rtp[0] & 0x20) != 0;
        let has_ext = (rtp[0] & 0x10) != 0;
        let csrc_count = (rtp[0] & 0x0F) as usize;
        let marker = (rtp[1] & 0x80) != 0;
        let pt = rtp[1] & 0x7F;
        if pt != self.expected_pt {
            return out;
        }
        let ts = u32::from_be_bytes([rtp[4], rtp[5], rtp[6], rtp[7]]);

        let mut off = 12 + csrc_count * 4;
        if has_ext {
            if off + 4 > rtp.len() {
                return out;
            }
            let ext_words = u16::from_be_bytes([rtp[off + 2], rtp[off + 3]]) as usize;
            off += 4 + ext_words * 4;
        }
        let mut end = rtp.len();
        if has_padding {
            if end == 0 {
                return out;
            }
            let pad = rtp[end - 1] as usize;
            if pad == 0 || pad > end - off {
                return out;
            }
            end -= pad;
        }
        if off >= end {
            return out;
        }

        // Timestamp boundary flushes any previous access unit cleanly
        if let Some(prev_ts) = self.current_ts
            && prev_ts != ts
            && let Some(au) = self.flush_au()
        {
            out.push(au);
        }
        self.current_ts = Some(ts);

        let payload = &rtp[off..end];
        let nal_type = payload[0] & 0x1F;
        match nal_type {
            1..=23 => {
                self.fu_active = false;
                self.fu_buf.clear();
                self.append_nalu(payload);
            }
            24 => {
                // STAP-A: sequence of [u16_be len][nalu]
                self.fu_active = false;
                self.fu_buf.clear();
                let mut p = 1usize;
                while p + 2 <= payload.len() {
                    let len = u16::from_be_bytes([payload[p], payload[p + 1]]) as usize;
                    p += 2;
                    if len == 0 || p + len > payload.len() {
                        break;
                    }
                    self.append_nalu(&payload[p..p + len]);
                    p += len;
                }
            }
            28 => {
                // FU-A fragmentation unit
                if payload.len() < 2 {
                    return out;
                }
                let fu_indicator = payload[0];
                let fu_header = payload[1];
                let start = (fu_header & 0x80) != 0;
                let end_flag = (fu_header & 0x40) != 0;
                let orig_type = fu_header & 0x1F;
                if start {
                    self.fu_buf.clear();
                    self.fu_buf.push((fu_indicator & 0xE0) | orig_type);
                    self.fu_buf.extend_from_slice(&payload[2..]);
                    self.fu_active = true;
                } else if self.fu_active {
                    self.fu_buf.extend_from_slice(&payload[2..]);
                }
                if end_flag && self.fu_active {
                    let nalu = std::mem::take(&mut self.fu_buf);
                    self.fu_active = false;
                    self.append_nalu(&nalu);
                }
            }
            _ => {}
        }

        if marker && let Some(au) = self.flush_au() {
            out.push(au);
        }
        out
    }

    fn append_nalu(&mut self, nalu: &[u8]) {
        if nalu.is_empty() {
            return;
        }
        let t = nalu[0] & 0x1F;
        if t == 7 || t == 8 {
            self.au_has_sps_pps = true;
            if t == 7 {
                self.cached_sps_pps.clear();
            }
            self.cached_sps_pps.extend_from_slice(&[0, 0, 0, 1]);
            self.cached_sps_pps.extend_from_slice(nalu);
        } else if t == 5 {
            self.au_has_idr = true;
        }
        self.au_buf.extend_from_slice(&[0, 0, 0, 1]);
        self.au_buf.extend_from_slice(nalu);
    }

    fn flush_au(&mut self) -> Option<Vec<u8>> {
        if self.au_buf.is_empty() {
            return None;
        }
        let mut au = Vec::new();
        if self.au_has_idr && !self.au_has_sps_pps && !self.cached_sps_pps.is_empty() {
            au.extend_from_slice(&self.cached_sps_pps);
        }
        au.extend_from_slice(&self.au_buf);
        self.au_buf.clear();
        self.au_has_idr = false;
        self.au_has_sps_pps = false;
        Some(au)
    }
}

// ---------------------------------------------------------------------------
// Native Windows & macOS HTTP/HTTPS MJPEG + RTSP-over-TCP Runtime Loops
// ---------------------------------------------------------------------------

#[cfg_attr(target_os = "linux", allow(dead_code))]
mod native_net {
    use std::{
        io::{self, Read, Write},
        net::{TcpStream, ToSocketAddrs},
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicU64, Ordering},
        },
        time::{Duration, Instant},
    };

    use anyhow::{Context, Result, anyhow, bail};
    use lecam_core::{ColorInfo, Fraction, Frame, FrameFormat, FramePool, PixelFormat};
    use parking_lot::Mutex;
    use rustls::{
        DigitallySignedStruct, Error as TlsError, SignatureScheme,
        client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        pki_types::{CertificateDer, ServerName, UnixTime},
    };

    use super::{
        ChunkedBodyDecoder, HttpBodyMode, MultipartMjpegParser, ParsedNetUrl, RtpH264Depacketizer,
        extract_next_jpeg_frame, find_bytes, parse_http_response_head, parse_jpeg_dimensions,
        parse_network_url, parse_sdp_video_track, sleep_interruptible,
    };
    use crate::{CaptureEvent, FrameSink, rtmp_ingest::H264DecoderSink};

    /// Verifier for local LAN IP cameras using self-signed HTTPS certificates while still
    /// cryptographically verifying TLS 1.2/1.3 handshake signatures via `ring`.
    #[derive(Debug)]
    struct LanSelfSignedCertVerifier {
        algs: rustls::crypto::WebPkiSupportedAlgorithms,
    }

    impl ServerCertVerifier for LanSelfSignedCertVerifier {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, TlsError> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, TlsError> {
            rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, TlsError> {
            rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.algs.supported_schemes()
        }
    }

    enum NetStream {
        Plain(TcpStream),
        Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
    }

    impl Read for NetStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self {
                Self::Plain(s) => s.read(buf),
                Self::Tls(s) => s.read(buf),
            }
        }
    }

    impl Write for NetStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self {
                Self::Plain(s) => s.write(buf),
                Self::Tls(s) => s.write(buf),
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            match self {
                Self::Plain(s) => s.flush(),
                Self::Tls(s) => s.flush(),
            }
        }
    }

    fn connect_tcp(parsed: &ParsedNetUrl) -> Result<TcpStream> {
        let addr_str = parsed.connect_addr();
        let mut addrs = addr_str
            .to_socket_addrs()
            .with_context(|| format!("Could not resolve host `{}`", parsed.host))?;
        let mut last_err: Option<io::Error> = None;
        for addr in &mut addrs {
            match TcpStream::connect_timeout(&addr, Duration::from_secs(4)) {
                Ok(stream) => {
                    let _ = stream.set_nodelay(true);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                    return Ok(stream);
                }
                Err(err) => last_err = Some(err),
            }
        }
        Err(anyhow!(
            "Could not connect to {addr_str}: {}",
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "no addresses found".to_owned())
        ))
    }

    #[allow(deprecated)]
    fn connect_stream(parsed: &ParsedNetUrl) -> Result<NetStream> {
        let tcp = connect_tcp(parsed)?;
        if !parsed.tls {
            return Ok(NetStream::Plain(tcp));
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = Arc::new(LanSelfSignedCertVerifier {
            algs: provider.signature_verification_algorithms,
        });
        let cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("TLS protocol config failed")?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        let server_name = ServerName::try_from(parsed.host.clone())
            .or_else(|_| ServerName::try_from("localhost"))
            .context("Invalid TLS server name")?;
        let conn = rustls::ClientConnection::new(Arc::new(cfg), server_name)
            .context("TLS ClientConnection init failed")?;
        Ok(NetStream::Tls(Box::new(rustls::StreamOwned::new(
            conn, tcp,
        ))))
    }

    fn read_http_headers(stream: &mut NetStream, stop: &AtomicBool) -> Result<(Vec<u8>, Vec<u8>)> {
        let mut buf = Vec::<u8>::with_capacity(4096);
        let mut tmp = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(8);

        while !stop.load(Ordering::Acquire) {
            if Instant::now() > deadline {
                bail!("Timed out waiting for HTTP response headers");
            }
            match stream.read(&mut tmp) {
                Ok(0) => bail!("Camera closed connection before sending HTTP headers"),
                Ok(n) => {
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") {
                        let rest = buf.split_off(pos + 4);
                        buf.truncate(pos);
                        return Ok((buf, rest));
                    }
                    if let Some(pos) = find_bytes(&buf, b"\n\n") {
                        let rest = buf.split_off(pos + 2);
                        buf.truncate(pos);
                        return Ok((buf, rest));
                    }
                    if buf.len() > 32 * 1024 {
                        bail!("HTTP response headers exceeded 32 KiB");
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        }
        bail!("Stopped")
    }

    pub(super) fn run_native_http_mjpeg_loop(
        initial_url: String,
        stop: Arc<AtomicBool>,
        pool: FramePool,
        sink: FrameSink,
    ) {
        let mut seq = 0u64;
        let mut backoff_ms = 1000u64;
        let mut reported_error = false;

        while !stop.load(Ordering::Acquire) {
            let mut active_url = initial_url.clone();
            let mut opened: Option<(NetStream, super::HttpResponseHead, Vec<u8>)> = None;

            for _hop in 0..5 {
                let Some(parsed) = parse_network_url(&active_url) else {
                    if !reported_error {
                        sink(CaptureEvent::Error(format!(
                            "Invalid HTTP camera URL: {active_url}"
                        )));
                        reported_error = true;
                    }
                    break;
                };
                let mut stream = match connect_stream(&parsed) {
                    Ok(s) => s,
                    Err(err) => {
                        if !reported_error {
                            sink(CaptureEvent::Error(format!("{err} — retrying…")));
                            reported_error = true;
                        }
                        break;
                    }
                };

                let mut req = format!(
                    "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: LeCam\r\nAccept: multipart/x-mixed-replace, image/jpeg, */*\r\nConnection: close\r\n",
                    parsed.path,
                    parsed.host_header()
                );
                if let Some(auth) = parsed.basic_auth_header() {
                    req.push_str(&format!("Authorization: {auth}\r\n"));
                }
                req.push_str("\r\n");

                if let Err(err) = stream
                    .write_all(req.as_bytes())
                    .and_then(|()| stream.flush())
                {
                    if !reported_error {
                        sink(CaptureEvent::Error(format!(
                            "Failed sending HTTP request ({err}) — retrying…"
                        )));
                        reported_error = true;
                    }
                    break;
                }

                let (hdr_bytes, initial_body) = match read_http_headers(&mut stream, &stop) {
                    Ok(v) => v,
                    Err(err) => {
                        if !stop.load(Ordering::Acquire) && !reported_error {
                            sink(CaptureEvent::Error(format!("{err} — retrying…")));
                            reported_error = true;
                        }
                        break;
                    }
                };

                let Some(head) = parse_http_response_head(&hdr_bytes) else {
                    if !reported_error {
                        sink(CaptureEvent::Error(
                            "Invalid HTTP response from camera — retrying…".to_owned(),
                        ));
                        reported_error = true;
                    }
                    break;
                };

                if matches!(head.status, 301 | 302 | 303 | 307 | 308)
                    && let Some(loc) = &head.location
                    && let Some(next_url) = parsed.resolve_redirect(loc)
                {
                    active_url = next_url;
                    continue;
                }

                if head.status == 401 {
                    if !reported_error {
                        sink(CaptureEvent::Error(
                            "HTTP 401 Unauthorized — include user:pass@ in the camera URL"
                                .to_owned(),
                        ));
                        reported_error = true;
                    }
                    break;
                }
                if head.status >= 400 {
                    if !reported_error {
                        sink(CaptureEvent::Error(format!(
                            "Camera returned HTTP {} — check the stream URL path (e.g. /video)",
                            head.status
                        )));
                        reported_error = true;
                    }
                    break;
                }

                opened = Some((stream, head, initial_body));
                break;
            }

            let Some((mut stream, head, initial_body)) = opened else {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                backoff_ms = (backoff_ms * 2).min(5000);
                continue;
            };

            struct HttpBodyProcessor {
                chunked_dec: Option<ChunkedBodyDecoder>,
                decoded_scratch: Vec<u8>,
                single_jpeg_buf: Vec<u8>,
                raw_acc: Vec<u8>,
                multipart: Option<MultipartMjpegParser>,
                is_single_jpeg: bool,
                single_len: Option<usize>,
                last_frame_at: Instant,
                got_frame_this_conn: bool,
            }

            impl HttpBodyProcessor {
                fn push_raw(
                    &mut self,
                    raw_in: &[u8],
                    pool: &FramePool,
                    sink: &FrameSink,
                    seq: &mut u64,
                ) -> Result<bool> {
                    let body_bytes: &[u8] = if let Some(dec) = self.chunked_dec.as_mut() {
                        self.decoded_scratch.clear();
                        dec.push(raw_in, &mut self.decoded_scratch)?;
                        &self.decoded_scratch
                    } else {
                        raw_in
                    };
                    if body_bytes.is_empty() {
                        return Ok(false);
                    }

                    if self.is_single_jpeg {
                        self.single_jpeg_buf.extend_from_slice(body_bytes);
                        if let Some(expected) = self.single_len
                            && self.single_jpeg_buf.len() >= expected
                        {
                            let jpeg = self.single_jpeg_buf[..expected].to_vec();
                            emit_mjpeg_frame(&jpeg, pool, sink, seq);
                            self.got_frame_this_conn = true;
                            self.last_frame_at = Instant::now();
                            return Ok(true);
                        }
                        return Ok(false);
                    }

                    if let Some(mp) = self.multipart.as_mut() {
                        for jpeg in mp.push_and_extract(body_bytes) {
                            emit_mjpeg_frame(&jpeg, pool, sink, seq);
                            self.got_frame_this_conn = true;
                            self.last_frame_at = Instant::now();
                        }
                    } else {
                        self.raw_acc.extend_from_slice(body_bytes);
                        if self.raw_acc.len() > 8 * 1024 * 1024 {
                            self.raw_acc.clear();
                        }
                        while let Some(jpeg) = extract_next_jpeg_frame(&mut self.raw_acc) {
                            emit_mjpeg_frame(&jpeg, pool, sink, seq);
                            self.got_frame_this_conn = true;
                            self.last_frame_at = Instant::now();
                        }
                    }
                    Ok(false)
                }

                fn flush_single_jpeg(&mut self, pool: &FramePool, sink: &FrameSink, seq: &mut u64) {
                    if self.is_single_jpeg && !self.single_jpeg_buf.is_empty() {
                        emit_mjpeg_frame(&self.single_jpeg_buf, pool, sink, seq);
                        self.got_frame_this_conn = true;
                        self.single_jpeg_buf.clear();
                    }
                }
            }

            let mut proc = HttpBodyProcessor {
                chunked_dec: head.chunked.then(ChunkedBodyDecoder::default),
                decoded_scratch: Vec::with_capacity(64 * 1024),
                single_jpeg_buf: Vec::with_capacity(128 * 1024),
                raw_acc: Vec::with_capacity(256 * 1024),
                multipart: match &head.mode {
                    HttpBodyMode::Multipart { boundary } => {
                        Some(MultipartMjpegParser::new(boundary))
                    }
                    _ => None,
                },
                is_single_jpeg: matches!(head.mode, HttpBodyMode::SingleJpeg { .. }),
                single_len: match head.mode {
                    HttpBodyMode::SingleJpeg { content_length } => content_length,
                    _ => None,
                },
                last_frame_at: Instant::now(),
                got_frame_this_conn: false,
            };

            let mut done_conn = matches!(
                proc.push_raw(&initial_body, &pool, &sink, &mut seq),
                Ok(true) | Err(_)
            );
            let mut chunk = [0u8; 32 * 1024];

            while !done_conn && !stop.load(Ordering::Acquire) {
                match stream.read(&mut chunk) {
                    Ok(0) => {
                        proc.flush_single_jpeg(&pool, &sink, &mut seq);
                        break;
                    }
                    Ok(n) => match proc.push_raw(&chunk[..n], &pool, &sink, &mut seq) {
                        Ok(true) => done_conn = true,
                        Ok(false) => {
                            if proc.chunked_dec.as_ref().is_some_and(|d| d.finished) {
                                proc.flush_single_jpeg(&pool, &sink, &mut seq);
                                done_conn = true;
                            }
                        }
                        Err(_) => done_conn = true,
                    },
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        if proc.got_frame_this_conn
                            && proc.last_frame_at.elapsed() >= Duration::from_secs(6)
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }

            if proc.got_frame_this_conn {
                backoff_ms = 1000;
                reported_error = false;
            }
            if stop.load(Ordering::Acquire) {
                break;
            }
            if proc.is_single_jpeg && proc.got_frame_this_conn {
                // Poll snapshot endpoints (e.g. /shot.jpg) smoothly at ~20 fps
                sleep_interruptible(&stop, Duration::from_millis(45));
            } else {
                sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                backoff_ms = (backoff_ms * 2).min(5000);
            }
        }
    }

    fn emit_mjpeg_frame(jpeg: &[u8], pool: &FramePool, sink: &FrameSink, seq: &mut u64) {
        if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
            return;
        }
        let (w, h) = parse_jpeg_dimensions(jpeg).unwrap_or((1280, 720));
        let data = pool.acquire_from_slice(jpeg);
        *seq = seq.wrapping_add(1);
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
            seq: *seq,
        }));
    }

    // --- Native RTSP-over-TCP (interleaved RTP/H.264 -> MF MFT / VideoToolbox) ---

    fn read_exact_interruptible(
        stream: &mut NetStream,
        buf: &mut [u8],
        stop: &AtomicBool,
    ) -> Result<()> {
        let mut got = 0usize;
        let mut stall_since = Instant::now();
        while got < buf.len() {
            if stop.load(Ordering::Acquire) {
                bail!("Stopped");
            }
            match stream.read(&mut buf[got..]) {
                Ok(0) => bail!("RTSP server closed connection"),
                Ok(n) => {
                    got += n;
                    stall_since = Instant::now();
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if stall_since.elapsed() > Duration::from_secs(6) {
                        bail!("RTSP stream timed out");
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn rtsp_exchange(
        stream: &mut NetStream,
        stop: &AtomicBool,
        method: &str,
        uri: &str,
        cseq: &mut u32,
        auth: Option<&str>,
        extra_headers: &str,
    ) -> Result<(u16, String, String)> {
        *cseq += 1;
        let mut req = format!("{method} {uri} RTSP/1.0\r\nCSeq: {cseq}\r\nUser-Agent: LeCam\r\n");
        if let Some(a) = auth {
            req.push_str(&format!("Authorization: {a}\r\n"));
        }
        req.push_str(extra_headers);
        req.push_str("\r\n");
        stream.write_all(req.as_bytes())?;
        stream.flush()?;

        let (hdr_bytes, mut body_bytes) = read_http_headers(stream, stop)?;
        let hdr_text = String::from_utf8_lossy(&hdr_bytes).into_owned();
        let status = hdr_text
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| anyhow!("Malformed RTSP response"))?;

        let mut content_len = 0usize;
        for line in hdr_text.lines() {
            if let Some((k, v)) = line.split_once(':')
                && k.trim().eq_ignore_ascii_case("content-length")
            {
                content_len = v.trim().parse().unwrap_or(0);
            }
        }
        if content_len > body_bytes.len() && content_len <= 256 * 1024 {
            let need = content_len - body_bytes.len();
            let prev = body_bytes.len();
            body_bytes.resize(content_len, 0);
            read_exact_interruptible(stream, &mut body_bytes[prev..prev + need], stop)?;
        }
        let body =
            String::from_utf8_lossy(&body_bytes[..content_len.min(body_bytes.len())]).into_owned();
        Ok((status, hdr_text, body))
    }

    pub(super) fn run_native_rtsp_loop(
        url: String,
        stop: Arc<AtomicBool>,
        pool: FramePool,
        sink: FrameSink,
    ) {
        let Some(parsed) = parse_network_url(&url) else {
            sink(CaptureEvent::Error(format!("Invalid RTSP URL: {url}")));
            return;
        };

        let sink_arc = Arc::new(Mutex::new(sink));
        let emit_err = |msg: String| {
            (sink_arc.lock())(CaptureEvent::Error(msg));
        };
        let seq = Arc::new(AtomicU64::new(0));
        let mut backoff_ms = 1000u64;
        let mut reported_error = false;

        while !stop.load(Ordering::Acquire) {
            let mut stream = match connect_stream(&parsed) {
                Ok(s) => s,
                Err(err) => {
                    if !reported_error {
                        emit_err(format!("{err} — retrying…"));
                        reported_error = true;
                    }
                    sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                    backoff_ms = (backoff_ms * 2).min(5000);
                    continue;
                }
            };

            let base_uri = parsed.url_without_auth();
            let auth_hdr = parsed.basic_auth_header();
            let mut cseq = 0u32;

            let _ = rtsp_exchange(
                &mut stream,
                &stop,
                "OPTIONS",
                &base_uri,
                &mut cseq,
                auth_hdr.as_deref(),
                "",
            );

            let (status, _hdrs, sdp) = match rtsp_exchange(
                &mut stream,
                &stop,
                "DESCRIBE",
                &base_uri,
                &mut cseq,
                auth_hdr.as_deref(),
                "Accept: application/sdp\r\n",
            ) {
                Ok(v) => v,
                Err(err) => {
                    if !stop.load(Ordering::Acquire) && !reported_error {
                        emit_err(format!("RTSP DESCRIBE failed ({err}) — retrying…"));
                        reported_error = true;
                    }
                    sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                    backoff_ms = (backoff_ms * 2).min(5000);
                    continue;
                }
            };

            if status == 401 {
                if !reported_error {
                    emit_err(
                        "RTSP 401 Unauthorized — include user:pass@ in the rtsp:// URL".to_owned(),
                    );
                    reported_error = true;
                }
                sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                backoff_ms = (backoff_ms * 2).min(5000);
                continue;
            }
            if status >= 400 {
                if !reported_error {
                    emit_err(format!(
                        "RTSP server returned {status} — check the RTSP stream URL"
                    ));
                    reported_error = true;
                }
                sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                backoff_ms = (backoff_ms * 2).min(5000);
                continue;
            }

            let Some(track) = parse_sdp_video_track(&sdp) else {
                if !reported_error {
                    emit_err("RTSP stream does not advertise an H.264 video track".to_owned());
                    reported_error = true;
                }
                sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                backoff_ms = (backoff_ms * 2).min(5000);
                continue;
            };

            let setup_uri =
                if track.control.starts_with("rtsp://") || track.control.starts_with("rtsps://") {
                    track.control.clone()
                } else if track.control.is_empty() || track.control == "*" {
                    base_uri.clone()
                } else if base_uri.ends_with('/') {
                    format!("{base_uri}{}", track.control.trim_start_matches('/'))
                } else {
                    format!("{base_uri}/{}", track.control.trim_start_matches('/'))
                };

            let (setup_status, setup_hdrs, _) = match rtsp_exchange(
                &mut stream,
                &stop,
                "SETUP",
                &setup_uri,
                &mut cseq,
                auth_hdr.as_deref(),
                "Transport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n",
            ) {
                Ok(v) => v,
                Err(err) => {
                    if !stop.load(Ordering::Acquire) && !reported_error {
                        emit_err(format!("RTSP SETUP failed ({err}) — retrying…"));
                        reported_error = true;
                    }
                    sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                    backoff_ms = (backoff_ms * 2).min(5000);
                    continue;
                }
            };
            if setup_status >= 400 {
                if !reported_error {
                    emit_err(format!("RTSP SETUP rejected with HTTP/RTSP {setup_status}"));
                    reported_error = true;
                }
                sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                backoff_ms = (backoff_ms * 2).min(5000);
                continue;
            }

            let session_id = setup_hdrs
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    if k.trim().eq_ignore_ascii_case("session") {
                        Some(v.trim().split(';').next().unwrap_or("").trim().to_owned())
                    } else {
                        None
                    }
                })
                .unwrap_or_default();
            let session_hdr = if session_id.is_empty() {
                String::new()
            } else {
                format!("Session: {session_id}\r\n")
            };

            let play_res = rtsp_exchange(
                &mut stream,
                &stop,
                "PLAY",
                &base_uri,
                &mut cseq,
                auth_hdr.as_deref(),
                &format!("{session_hdr}Range: npt=0.000-\r\n"),
            );
            if play_res.is_err() {
                sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                backoff_ms = (backoff_ms * 2).min(5000);
                continue;
            }

            let pool_cb = pool.clone();
            let sink_cb = Arc::clone(&sink_arc);
            let seq_cb = Arc::clone(&seq);
            let decoder = match H264DecoderSink::start_with_callback(Arc::new(move |w, h, nv12| {
                let s = seq_cb.fetch_add(1, Ordering::Relaxed) + 1;
                let data = pool_cb.acquire_from_slice(&nv12);
                (sink_cb.lock())(CaptureEvent::Frame(Frame {
                    format: FrameFormat {
                        fourcc: PixelFormat::Nv12,
                        width: w,
                        height: h,
                        interval: Fraction::from_fps(30),
                        colorspace: ColorInfo::default(),
                    },
                    data,
                    ts: crate::monotonic_now(),
                    seq: s,
                }));
            })) {
                Ok(d) => d,
                Err(err) => {
                    emit_err(format!("Failed starting native H.264 decoder: {err}"));
                    return;
                }
            };

            let mut depack = RtpH264Depacketizer::new(track.payload_type, track.sprop_annex_b);
            let mut last_keepalive = Instant::now();
            let mut pkt_buf = Vec::<u8>::with_capacity(65_536);
            backoff_ms = 1000;
            reported_error = false;

            while !stop.load(Ordering::Acquire) {
                let mut lead = [0u8; 1];
                match stream.read(&mut lead) {
                    Ok(0) => break,
                    Ok(_) => {
                        if lead[0] == b'$' {
                            let mut ihdr = [0u8; 3];
                            if read_exact_interruptible(&mut stream, &mut ihdr, &stop).is_err() {
                                break;
                            }
                            let channel = ihdr[0];
                            let len = u16::from_be_bytes([ihdr[1], ihdr[2]]) as usize;
                            pkt_buf.resize(len, 0);
                            if read_exact_interruptible(&mut stream, &mut pkt_buf, &stop).is_err() {
                                break;
                            }
                            if channel == 0 {
                                for au in depack.push_rtp_packet(&pkt_buf) {
                                    decoder.push_annex_b(au);
                                }
                            }
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => break,
                }

                if last_keepalive.elapsed() >= Duration::from_secs(25) {
                    cseq += 1;
                    let mut ka =
                        format!("OPTIONS {base_uri} RTSP/1.0\r\nCSeq: {cseq}\r\n{session_hdr}");
                    if let Some(a) = &auth_hdr {
                        ka.push_str(&format!("Authorization: {a}\r\n"));
                    }
                    ka.push_str("\r\n");
                    if stream.write_all(ka.as_bytes()).is_err() {
                        break;
                    }
                    last_keepalive = Instant::now();
                }
            }

            if !stop.load(Ordering::Acquire) {
                sleep_interruptible(&stop, Duration::from_millis(backoff_ms));
                backoff_ms = (backoff_ms * 2).min(5000);
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
use native_net::{run_native_http_mjpeg_loop, run_native_rtsp_loop};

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

    /// Builds a valid JPEG containing an APP1 EXIF segment with an embedded thumbnail
    /// (`0xFF 0xD8 ... 0xFF 0xD9` inside APP1) followed by SOF0, SOS, entropy bytes, and true EOI.
    fn make_jpeg_with_exif_thumbnail(payload_byte: u8) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8]; // Outer SOI
        // APP1 EXIF segment containing a nested thumbnail SOI + EOI!
        let exif_payload = [
            b'E', b'x', b'i', b'f', 0x00, 0x00, 0xFF, 0xD8, 0x11, 0x22, 0xFF, 0xD9,
        ];
        let app1_len = (exif_payload.len() + 2) as u16;
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&app1_len.to_be_bytes());
        out.extend_from_slice(&exif_payload);
        // SOF0 declaring 1280x720
        out.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x02, 0xD0, 0x05, 0x00, 0x03, 0x01, 0x11, 0x00,
        ]);
        // SOS header (len = 6) + entropy scan with stuffed 0xFF 0x00 + true outer EOI
        out.extend_from_slice(&[
            0xFF,
            0xDA,
            0x00,
            0x06,
            0x01,
            0x00,
            0x00,
            0x3F,
            payload_byte,
            0xFF,
            0x00,
            payload_byte,
            0xFF,
            0xD9,
        ]);
        out
    }

    #[test]
    fn parses_sof0_jpeg_dimensions() {
        let jpeg = make_jpeg_with_exif_thumbnail(0x42);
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

        let auth_url =
            parse_network_url("http://admin:secret@192.168.1.10:8080/video").expect("auth url");
        assert_eq!(auth_url.connect_addr(), "192.168.1.10:8080");
        assert_eq!(auth_url.host_header(), "192.168.1.10:8080");
        assert_eq!(
            auth_url.auth,
            Some(("admin".to_owned(), "secret".to_owned()))
        );
        assert!(auth_url.basic_auth_header().unwrap().starts_with("Basic "));

        let mut buf = b"--boundary\r\nContent-Type: image/jpeg\r\n\r\n".to_vec();
        buf.extend_from_slice(&[0xFF, 0xD8, 0xAA, 0xBB, 0xFF, 0xD9]);
        buf.extend_from_slice(b"\r\n--boundary\r\n");
        let frame = extract_next_jpeg_frame(&mut buf).expect("jpeg frame");
        assert_eq!(frame, vec![0xFF, 0xD8, 0xAA, 0xBB, 0xFF, 0xD9]);
        assert!(extract_next_jpeg_frame(&mut buf).is_none());
    }

    #[test]
    fn jpeg_extractor_skips_embedded_exif_thumbnail_eoi() {
        let full_jpeg = make_jpeg_with_exif_thumbnail(0x77);
        let mut buf = full_jpeg.clone();
        buf.extend_from_slice(b"\r\n--BoundaryString\r\n");
        let extracted = extract_next_jpeg_frame(&mut buf).expect("full jpeg");
        assert_eq!(
            extracted, full_jpeg,
            "Must NOT truncate at embedded EXIF thumbnail EOI"
        );
    }

    #[test]
    fn chunked_ip_webcam_multipart_stream_decodes_cleanly() {
        let head = parse_http_response_head(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: multipart/x-mixed-replace; boundary=--BoundaryString",
        )
        .expect("http head");
        assert_eq!(head.status, 200);
        assert!(head.chunked);
        let boundary = match head.mode {
            HttpBodyMode::Multipart { boundary } => boundary,
            other => panic!("expected multipart, got {other:?}"),
        };
        assert_eq!(boundary, "BoundaryString");

        let jpeg1 = make_jpeg_with_exif_thumbnail(0x11);
        let jpeg2 = make_jpeg_with_exif_thumbnail(0x22);

        // Build realistic multipart body: Part 1 with Content-Length, Part 2 boundary-delimited
        let mut raw_body = Vec::new();
        raw_body.extend_from_slice(
            format!(
                "--BoundaryString\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                jpeg1.len()
            )
            .as_bytes(),
        );
        raw_body.extend_from_slice(&jpeg1);
        raw_body.extend_from_slice(b"\r\n--BoundaryString\r\nContent-Type: image/jpeg\r\n\r\n");
        raw_body.extend_from_slice(&jpeg2);
        raw_body.extend_from_slice(b"\r\n--BoundaryString\r\n");

        // Wrap raw_body in tiny 19-byte HTTP/1.1 chunked transfer frames to stress fragmentation
        let mut chunked_wire = Vec::new();
        for piece in raw_body.chunks(19) {
            chunked_wire.extend_from_slice(format!("{:X}\r\n", piece.len()).as_bytes());
            chunked_wire.extend_from_slice(piece);
            chunked_wire.extend_from_slice(b"\r\n");
        }
        chunked_wire.extend_from_slice(b"0\r\n\r\n");

        let mut chunk_dec = ChunkedBodyDecoder::default();
        let mut mp = MultipartMjpegParser::new(&boundary);
        let mut out_frames = Vec::new();
        let mut scratch = Vec::new();
        for slice in chunked_wire.chunks(7) {
            scratch.clear();
            chunk_dec.push(slice, &mut scratch).expect("dechunk");
            out_frames.extend(mp.push_and_extract(&scratch));
        }

        assert!(chunk_dec.finished);
        assert_eq!(out_frames.len(), 2);
        assert_eq!(out_frames[0], jpeg1);
        assert_eq!(out_frames[1], jpeg2);
    }

    #[test]
    fn parses_sdp_and_depacketizes_rtp_h264_fua_and_stap_a() {
        let sps_b64 = base64::engine::general_purpose::STANDARD.encode([0x67, 0x42, 0x00, 0x1E]);
        let pps_b64 = base64::engine::general_purpose::STANDARD.encode([0x68, 0xCE, 0x38, 0x80]);
        let sdp = format!(
            "v=0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=fmtp:96 packetization-mode=1; sprop-parameter-sets={sps_b64},{pps_b64}\r\na=control:trackID=0\r\n"
        );
        let track = parse_sdp_video_track(&sdp).expect("sdp video track");
        assert_eq!(track.payload_type, 96);
        assert_eq!(track.control, "trackID=0");
        assert!(track.is_h264);
        assert!(track.sprop_annex_b.starts_with(&[0, 0, 0, 1, 0x67]));

        let mut depack = RtpH264Depacketizer::new(track.payload_type, track.sprop_annex_b);

        // Fragment an IDR slice (0x65, 0xAA, 0xBB, 0xCC) across two FU-A RTP packets
        let mut pkt1 = vec![
            0x80, 0x60, 0x00, 0x01, 0x00, 0x00, 0x0B, 0xB8, 0x12, 0x34, 0x56, 0x78,
        ];
        pkt1.extend_from_slice(&[0x7C, 0x85, 0xAA, 0xBB]); // FU-A start, IDR(5)
        assert!(depack.push_rtp_packet(&pkt1).is_empty());

        let mut pkt2 = vec![
            0x80, 0xE0, 0x00, 0x02, 0x00, 0x00, 0x0B, 0xB8, 0x12, 0x34, 0x56, 0x78,
        ]; // marker=1
        pkt2.extend_from_slice(&[0x7C, 0x45, 0xCC]); // FU-A end, IDR(5)
        let aus = depack.push_rtp_packet(&pkt2);
        assert_eq!(aus.len(), 1);
        // Must prepend cached SPS/PPS before IDR slice
        assert!(aus[0].starts_with(&[0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1E]));
        assert!(aus[0].ends_with(&[0, 0, 0, 1, 0x65, 0xAA, 0xBB, 0xCC]));
    }

    #[test]
    fn native_http_mjpeg_client_streams_chunked_ip_webcam_over_loopback_tcp() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let expected_jpeg = make_jpeg_with_exif_thumbnail(0x55);
        let server_jpeg = expected_jpeg.clone();

        let server = thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut req_buf = [0u8; 1024];
            let _ = sock.read(&mut req_buf);
            let req_text = String::from_utf8_lossy(&req_buf);
            assert!(
                req_text.contains("GET /video HTTP/1.1"),
                "unexpected request: {req_text}"
            );
            assert!(
                req_text.contains("Authorization: Basic "),
                "missing Basic auth header: {req_text}"
            );

            let mut part = Vec::new();
            part.extend_from_slice(
                format!(
                    "--BoundaryString\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                    server_jpeg.len()
                )
                .as_bytes(),
            );
            part.extend_from_slice(&server_jpeg);
            part.extend_from_slice(b"\r\n");

            let resp_hdr = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: multipart/x-mixed-replace; boundary=--BoundaryString\r\n\r\n";
            let _ = sock.write_all(resp_hdr.as_bytes());
            for _ in 0..3 {
                for slice in part.chunks(23) {
                    let _ = sock.write_all(format!("{:x}\r\n", slice.len()).as_bytes());
                    let _ = sock.write_all(slice);
                    let _ = sock.write_all(b"\r\n");
                }
            }
            let _ = sock.write_all(b"0\r\n\r\n");
            let _ = sock.flush();
        });

        let stop = Arc::new(AtomicBool::new(false));
        let stop_cb = Arc::clone(&stop);
        let received = Arc::new(parking_lot::Mutex::new(Vec::<Vec<u8>>::new()));
        let received_cb = Arc::clone(&received);
        let sink: FrameSink = Box::new(move |ev| {
            if let CaptureEvent::Frame(f) = ev {
                let mut g = received_cb.lock();
                g.push(f.data.to_vec());
                if g.len() >= 2 {
                    stop_cb.store(true, Ordering::Release);
                }
            }
        });

        let pool = FramePool::new(4);
        let url = format!("http://user:pass@127.0.0.1:{port}/video");
        let client_stop = Arc::clone(&stop);
        let client = thread::spawn(move || {
            native_net::run_native_http_mjpeg_loop(url, client_stop, pool, sink);
        });

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && received.lock().len() < 2 {
            thread::sleep(Duration::from_millis(20));
        }
        stop.store(true, Ordering::Release);
        let _ = client.join();
        let _ = server.join();

        let frames = received.lock();
        assert!(
            frames.len() >= 2,
            "expected >=2 decoded MJPEG frames over chunked TCP, got {}",
            frames.len()
        );
        assert_eq!(frames[0], expected_jpeg);
        assert_eq!(frames[1], expected_jpeg);
    }
}
