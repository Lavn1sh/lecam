#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

//! Pure-Rust on-demand RTMP 1.0 push-ingest server for Larix Broadcaster, OBS, Moblin, etc.
//!
//! - Listens on the first available TCP port in `1935..=1945` (`rtmp://<lan-ip>:<port>/live/lecam`)
//!   only while explicitly started (zero open ports when off).
//! - Parses RTMP 1.0 handshake, chunk streams, AMF0 publish commands (`connect`, `createStream`,
//!   `publish`), and AVC/H.264 FLV video tags (`AVCDecoderConfigurationRecord` + length-prefixed
//!   NALUs → Annex-B byte stream).
//! - Feeds Annex-B H.264 access units directly into GStreamer (`appsrc ! h264parse ! decodebin !
//!   videoconvert ! video/x-raw,format=NV12 ! appsink`), automatically utilizing NVDEC / Vulkan /
//!   VA-API hardware decoding when available.

#[cfg(target_os = "linux")]
use std::sync::OnceLock;
use std::{
    collections::HashMap,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[cfg(target_os = "linux")]
use anyhow::anyhow;
use anyhow::{Context, Result, bail};
use crossbeam_channel::{Receiver, Sender, bounded};
#[cfg(target_os = "linux")]
use gstreamer as gst;
#[cfg(target_os = "linux")]
use gstreamer::prelude::*;
#[cfg(target_os = "linux")]
use gstreamer_app as gst_app;
use lecam_core::{
    BackendKind, ColorInfo, ControlDesc, DeviceId, DeviceInfo, FormatCaps, Fraction, Frame,
    FrameFormat, FramePool, PixelFormat, RtmpIngestState, SizeCaps,
};
use parking_lot::Mutex;

#[cfg(target_os = "linux")]
use crate::phone_link::detect_lan_ipv4;
use crate::{CaptureDevice, CaptureEvent, FrameSink, StreamHandle, network::monotonic_now};

pub const RTMP_INGEST_DEVICE_ID: &str = "rtmp://ingest";
const RTMP_HANDSHAKE_SIZE: usize = 1536;
const MAX_RTMP_MSG_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_CHUNK_SIZE: usize = 128;

#[cfg(target_os = "linux")]
static GST_INIT: OnceLock<Result<(), String>> = OnceLock::new();

#[cfg(target_os = "linux")]
fn ensure_gst_init() -> Result<()> {
    match GST_INIT.get_or_init(|| gst::init().map_err(|e| e.to_string())) {
        Ok(()) => Ok(()),
        Err(msg) => Err(anyhow!("GStreamer init failed: {msg}")),
    }
}

pub fn rtmp_ingest_device_info(url_hint: Option<&str>) -> DeviceInfo {
    DeviceInfo {
        id: DeviceId::new(RTMP_INGEST_DEVICE_ID),
        path: url_hint.unwrap_or("rtmp://ingest").to_owned(),
        name: "Larix / RTMP Ingest".to_owned(),
        driver: "lecam-rtmp-ingest".to_owned(),
        bus_info: "rtmp-h264".to_owned(),
        driver_version: env!("CARGO_PKG_VERSION").to_owned(),
        capabilities: vec!["VIDEO_CAPTURE".to_owned(), "RTMP_INGEST".to_owned()],
        usb_vendor_id: None,
        usb_product_id: None,
        serial: None,
        media_node: None,
        backend: BackendKind::Network,
        is_loopback: false,
    }
}

/// Decoded NV12 frame emitted by the RTMP ingest pipeline.
pub struct DecodedIngestFrame {
    pub width: u32,
    pub height: u32,
    pub nv12: Vec<u8>,
}

/// Shared latest-frame hub connecting `RtmpIngestServer` to `RtmpIngestDevice`.
#[derive(Clone)]
pub struct RtmpIngestHub {
    inner: Arc<RtmpIngestHubInner>,
}

struct RtmpIngestHubInner {
    frame_tx: Sender<DecodedIngestFrame>,
    frame_rx: Receiver<DecodedIngestFrame>,
    publishers: AtomicU32,
    frames_received: AtomicU64,
    active_url: Mutex<Option<String>>,
}

impl RtmpIngestHub {
    pub fn new() -> Self {
        // Single-slot latest-wins channel for minimal glass-to-glass latency.
        let (frame_tx, frame_rx) = bounded(1);
        Self {
            inner: Arc::new(RtmpIngestHubInner {
                frame_tx,
                frame_rx,
                publishers: AtomicU32::new(0),
                frames_received: AtomicU64::new(0),
                active_url: Mutex::new(None),
            }),
        }
    }

    pub fn push_nv12(&self, frame: DecodedIngestFrame) {
        while self.inner.frame_tx.is_full() {
            let _ = self.inner.frame_rx.try_recv();
        }
        if self.inner.frame_tx.try_send(frame).is_ok() {
            self.inner.frames_received.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn publishers(&self) -> u32 {
        self.inner.publishers.load(Ordering::Acquire)
    }

    pub fn frames_received(&self) -> u64 {
        self.inner.frames_received.load(Ordering::Relaxed)
    }

    pub fn open_device(&self) -> RtmpIngestDevice {
        let url = self.inner.active_url.lock().clone();
        RtmpIngestDevice {
            hub: self.clone(),
            info: rtmp_ingest_device_info(url.as_deref()),
            pool: FramePool::new(4),
        }
    }
}

impl Default for RtmpIngestHub {
    fn default() -> Self {
        Self::new()
    }
}

pub struct RtmpIngestDevice {
    hub: RtmpIngestHub,
    info: DeviceInfo,
    pool: FramePool,
}

impl CaptureDevice for RtmpIngestDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn formats(&self) -> Result<Vec<FormatCaps>> {
        Ok(vec![FormatCaps {
            fourcc: PixelFormat::Nv12,
            description: "RTMP H.264 Push Ingest (native)".to_owned(),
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
        bail!("RTMP ingest device has no hardware control {id}")
    }

    fn set_control(&self, id: u32, _value: i64) -> Result<i64> {
        bail!("RTMP ingest device has no hardware control {id}")
    }

    fn start(&mut self, fmt: &FrameFormat, sink: FrameSink) -> Result<StreamHandle> {
        let rx = self.hub.inner.frame_rx.clone();
        let pool = self.pool.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let negotiated = *fmt;

        let join = thread::Builder::new()
            .name("lecam-rtmp-capture".to_owned())
            .spawn(move || {
                let mut seq = 0u64;
                while !stop_worker.load(Ordering::Acquire) {
                    match rx.recv_timeout(Duration::from_millis(120)) {
                        Ok(dec) => {
                            let buf = pool.acquire_from_slice(&dec.nv12);
                            let frame = Frame {
                                data: buf,
                                format: FrameFormat {
                                    fourcc: PixelFormat::Nv12,
                                    width: dec.width,
                                    height: dec.height,
                                    interval: Fraction::from_fps(30),
                                    colorspace: ColorInfo::default(),
                                },
                                ts: monotonic_now(),
                                seq,
                            };
                            seq = seq.wrapping_add(1);
                            sink(CaptureEvent::Frame(frame));
                        }
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .context("failed spawning RTMP capture thread")?;

        Ok(StreamHandle::new(
            negotiated,
            move || {
                stop.store(true, Ordering::Release);
            },
            join,
        ))
    }
}

/// On-demand local RTMP push ingest server (`rtmp://<lan-ip>:<port>/live/lecam`).
pub struct RtmpIngestServer {
    hub: RtmpIngestHub,
    port: u16,
    lan_ip: Option<Ipv4Addr>,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl RtmpIngestServer {
    pub fn start(hub: RtmpIngestHub) -> Result<Self> {
        #[cfg(target_os = "linux")]
        {
            ensure_gst_init()?;
            if gst::ElementFactory::find("h264parse").is_none() {
                bail!(
                    "GStreamer plugin `h264parse` (gst-plugins-bad) is required for RTMP H.264 ingest"
                );
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = hub;
            bail!(
                "RTMP H.264 hardware decode on {} is scheduled for the native media track (use Phone Link QR/USB in the meantime)",
                std::env::consts::OS
            );
        }
        #[cfg(target_os = "linux")]
        {
            let lan_ip = detect_lan_ipv4();
            let (listener, port) = bind_first_available_port(1935..=1945)?;
            listener
                .set_nonblocking(true)
                .context("failed setting RTMP listener nonblocking")?;

            let url = format_rtmp_url(lan_ip, port);
            *hub.inner.active_url.lock() = Some(url);

            let stop = Arc::new(AtomicBool::new(false));
            let stop_accept = Arc::clone(&stop);
            let hub_accept = hub.clone();

            let accept_thread = thread::Builder::new()
                .name("lecam-rtmp-server".to_owned())
                .spawn(move || {
                    while !stop_accept.load(Ordering::Acquire) {
                        match listener.accept() {
                            Ok((stream, _peer)) => {
                                let hub_c = hub_accept.clone();
                                let stop_c = Arc::clone(&stop_accept);
                                let _ = thread::Builder::new()
                                    .name("lecam-rtmp-conn".to_owned())
                                    .spawn(move || {
                                        handle_rtmp_connection(stream, hub_c, stop_c);
                                    });
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(50));
                            }
                            Err(e) => {
                                tracing::warn!("RTMP accept error: {e}");
                                thread::sleep(Duration::from_millis(100));
                            }
                        }
                    }
                })
                .context("failed spawning RTMP accept thread")?;

            Ok(Self {
                hub,
                port,
                lan_ip,
                stop,
                accept_thread: Some(accept_thread),
            })
        }
    }

    pub fn state(&self, last_error: Option<String>) -> RtmpIngestState {
        RtmpIngestState {
            running: true,
            ingest_url: Some(format_rtmp_url(self.lan_ip, self.port)),
            port: self.port,
            connected_publishers: self.hub.publishers(),
            last_error,
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(j) = self.accept_thread.take() {
            let _ = j.join();
        }
    }
}

impl Drop for RtmpIngestServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn format_rtmp_url(lan_ip: Option<Ipv4Addr>, port: u16) -> String {
    let host = lan_ip
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    if port == 1935 {
        format!("rtmp://{host}/live/lecam")
    } else {
        format!("rtmp://{host}:{port}/live/lecam")
    }
}

fn bind_first_available_port(range: std::ops::RangeInclusive<u16>) -> Result<(TcpListener, u16)> {
    for port in range {
        if let Ok(listener) = TcpListener::bind(("0.0.0.0", port)) {
            return Ok((listener, port));
        }
    }
    bail!("No free TCP port available in 1935..=1945 for RTMP ingest")
}

/// Hardware/software GStreamer Annex-B H.264 decoder feeding `RtmpIngestHub`.
#[cfg(target_os = "linux")]
struct H264DecoderSink {
    pipeline: gst::Pipeline,
    appsrc: gst_app::AppSrc,
    stop: Arc<AtomicBool>,
    pull_thread: Option<JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
impl H264DecoderSink {
    fn start(hub: RtmpIngestHub) -> Result<Self> {
        ensure_gst_init()?;
        let desc = "appsrc name=src is-live=true format=time do-timestamp=true caps=\"video/x-h264,stream-format=byte-stream,alignment=au\" ! h264parse ! decodebin ! videoconvert ! video/x-raw,format=NV12 ! appsink name=sink sync=false max-buffers=1 drop=true enable-last-sample=false";
        let pipeline = gst::parse::launch(desc)
            .with_context(|| format!("failed launching H.264 decoder pipeline: {desc}"))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("parsed element was not a GstPipeline"))?;

        let appsrc = pipeline
            .by_name("src")
            .context("missing appsrc")?
            .downcast::<gst_app::AppSrc>()
            .map_err(|_| anyhow!("src not AppSrc"))?;
        let appsink = pipeline
            .by_name("sink")
            .context("missing appsink")?
            .downcast::<gst_app::AppSink>()
            .map_err(|_| anyhow!("sink not AppSink"))?;

        pipeline
            .set_state(gst::State::Playing)
            .context("failed starting H.264 decoder pipeline")?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_pull = Arc::clone(&stop);

        let pull_thread = thread::Builder::new()
            .name("lecam-rtmp-decode".to_owned())
            .spawn(move || {
                while !stop_pull.load(Ordering::Acquire) {
                    if let Some(sample) =
                        appsink.try_pull_sample(Some(gst::ClockTime::from_mseconds(120)))
                        && let (Some(buf), Some(caps)) = (sample.buffer(), sample.caps())
                        && let Some(s) = caps.structure(0)
                        && let (Ok(w), Ok(h)) = (s.get::<i32>("width"), s.get::<i32>("height"))
                        && w >= 16
                        && h >= 16
                        && let Ok(map) = buf.map_readable()
                    {
                        hub.push_nv12(DecodedIngestFrame {
                            width: w as u32,
                            height: h as u32,
                            nv12: map.as_slice().to_vec(),
                        });
                    }
                }
            })
            .context("failed spawning H.264 decode pull thread")?;

        Ok(Self {
            pipeline,
            appsrc,
            stop,
            pull_thread: Some(pull_thread),
        })
    }

    fn push_annex_b(&self, data: Vec<u8>) {
        if data.is_empty() {
            return;
        }
        let buf = gst::Buffer::from_mut_slice(data);
        let _ = self.appsrc.push_buffer(buf);
    }
}

#[cfg(target_os = "linux")]
impl Drop for H264DecoderSink {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.appsrc.end_of_stream();
        let _ = self.pipeline.set_state(gst::State::Null);
        if let Some(j) = self.pull_thread.take() {
            let _ = j.join();
        }
    }
}

#[cfg(not(target_os = "linux"))]
struct H264DecoderSink;

#[cfg(not(target_os = "linux"))]
impl H264DecoderSink {
    fn start(_hub: RtmpIngestHub) -> Result<Self> {
        bail!(
            "Native H.264 decoder for RTMP ingest on {} is not yet enabled",
            std::env::consts::OS
        )
    }

    fn push_annex_b(&self, _data: Vec<u8>) {}
}

#[derive(Default)]
struct ChunkHeaderState {
    timestamp: u32,
    timestamp_delta: u32,
    msg_len: usize,
    msg_type: u8,
    msg_stream_id: u32,
    payload: Vec<u8>,
}

fn handle_rtmp_connection(mut stream: TcpStream, hub: RtmpIngestHub, stop: Arc<AtomicBool>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    if perform_rtmp_handshake(&mut stream).is_err() {
        return;
    }

    let mut in_chunk_size = DEFAULT_CHUNK_SIZE;
    let mut out_chunk_size = DEFAULT_CHUNK_SIZE;
    let mut cs_states: HashMap<u32, ChunkHeaderState> = HashMap::new();
    let mut publishing = false;
    let mut decoder: Option<H264DecoderSink> = None;
    let mut avc_cfg: Option<AvcConfig> = None;

    struct PubGuard<'a> {
        hub: &'a RtmpIngestHub,
        active: bool,
    }
    impl Drop for PubGuard<'_> {
        fn drop(&mut self) {
            if self.active {
                self.hub.inner.publishers.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }
    let mut pub_guard = PubGuard {
        hub: &hub,
        active: false,
    };

    while !stop.load(Ordering::Acquire) {
        let msg = match read_rtmp_message(&mut stream, &mut cs_states, in_chunk_size) {
            Ok(Some(m)) => m,
            Ok(None) => continue,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        };

        match msg.msg_type {
            1 => {
                // Set Chunk Size
                if msg.payload.len() >= 4 {
                    let sz = u32::from_be_bytes([
                        msg.payload[0],
                        msg.payload[1],
                        msg.payload[2],
                        msg.payload[3],
                    ]) & 0x7FFF_FFFF;
                    if (1..=65536).contains(&sz) {
                        in_chunk_size = sz as usize;
                    }
                }
            }
            20 => {
                // AMF0 Command Message
                if let Some((cmd, tx_id)) = parse_amf0_command(&msg.payload) {
                    match cmd.as_str() {
                        "connect" => {
                            let _ = send_control_u32(&mut stream, 5, 2_500_000, out_chunk_size);
                            let _ = send_peer_bandwidth(&mut stream, 2_500_000, 2, out_chunk_size);
                            out_chunk_size = 4096;
                            let _ = send_control_u32(&mut stream, 1, 4096, 128);
                            let _ = send_user_control_stream_begin(&mut stream, 0, out_chunk_size);
                            let reply = build_connect_result(tx_id);
                            if send_rtmp_message(&mut stream, 3, 20, 0, &reply, out_chunk_size)
                                .is_err()
                            {
                                break;
                            }
                        }
                        "releaseStream" | "FCPublish" => {
                            let reply = build_simple_result(tx_id, None);
                            let _ =
                                send_rtmp_message(&mut stream, 3, 20, 0, &reply, out_chunk_size);
                        }
                        "createStream" => {
                            let reply = build_simple_result(tx_id, Some(1.0));
                            if send_rtmp_message(&mut stream, 3, 20, 0, &reply, out_chunk_size)
                                .is_err()
                            {
                                break;
                            }
                        }
                        "publish" => {
                            let _ = send_user_control_stream_begin(&mut stream, 1, out_chunk_size);
                            let status = build_on_status(
                                "status",
                                "NetStream.Publish.Start",
                                "LeCam RTMP ingest started",
                            );
                            if send_rtmp_message(&mut stream, 5, 20, 1, &status, out_chunk_size)
                                .is_err()
                            {
                                break;
                            }
                            if !publishing {
                                publishing = true;
                                hub.inner.publishers.fetch_add(1, Ordering::AcqRel);
                                pub_guard.active = true;
                                match H264DecoderSink::start(hub.clone()) {
                                    Ok(dec) => decoder = Some(dec),
                                    Err(err) => {
                                        tracing::warn!("RTMP H.264 decoder start failed: {err}");
                                    }
                                }
                            }
                        }
                        "FCUnpublish" | "deleteStream" => {
                            break;
                        }
                        _ => {}
                    }
                }
            }
            9 if publishing => {
                // FLV Video Tag
                if let Some(annex_b) = handle_flv_video_tag(&msg.payload, &mut avc_cfg)
                    && let Some(dec) = &decoder
                {
                    dec.push_annex_b(annex_b);
                }
            }
            _ => {}
        }
    }
}

fn perform_rtmp_handshake(stream: &mut TcpStream) -> io::Result<()> {
    let mut c0 = [0u8; 1];
    read_exact_rtmp(stream, &mut c0)?;
    if c0[0] != 0x03 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported RTMP version",
        ));
    }
    let mut c1 = vec![0u8; RTMP_HANDSHAKE_SIZE];
    read_exact_rtmp(stream, &mut c1)?;

    // Send S0 (0x03) + S1 (1536 bytes) + S2 (echo of C1)
    let mut resp = Vec::with_capacity(1 + RTMP_HANDSHAKE_SIZE * 2);
    resp.push(0x03);
    resp.extend_from_slice(&[0u8; RTMP_HANDSHAKE_SIZE]);
    resp.extend_from_slice(&c1);
    stream.write_all(&resp)?;
    stream.flush()?;

    let mut c2 = vec![0u8; RTMP_HANDSHAKE_SIZE];
    read_exact_rtmp(stream, &mut c2)?;
    Ok(())
}

struct RtmpMessage {
    msg_type: u8,
    payload: Vec<u8>,
}

fn read_exact_rtmp<S: Read>(stream: &mut S, buf: &mut [u8]) -> io::Result<()> {
    let mut off = 0;
    while off < buf.len() {
        match stream.read(&mut buf[off..]) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof")),
            Ok(n) => off += n,
            Err(e)
                if e.kind() == io::ErrorKind::Interrupted
                    || (off > 0
                        && (e.kind() == io::ErrorKind::WouldBlock
                            || e.kind() == io::ErrorKind::TimedOut)) =>
            {
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_rtmp_message<S: Read>(
    stream: &mut S,
    states: &mut HashMap<u32, ChunkHeaderState>,
    chunk_size: usize,
) -> io::Result<Option<RtmpMessage>> {
    let mut b0 = [0u8; 1];
    read_exact_rtmp(stream, &mut b0)?;
    let fmt = (b0[0] >> 6) & 0x03;
    let mut csid = u32::from(b0[0] & 0x3F);
    if csid == 0 {
        let mut b1 = [0u8; 1];
        read_exact_rtmp(stream, &mut b1)?;
        csid = u32::from(b1[0]) + 64;
    } else if csid == 1 {
        let mut b12 = [0u8; 2];
        read_exact_rtmp(stream, &mut b12)?;
        csid = u32::from(b12[0]) + u32::from(b12[1]) * 256 + 64;
    }

    let st = states.entry(csid).or_default();
    let has_ext_ts = match fmt {
        0 => {
            let mut h = [0u8; 11];
            read_exact_rtmp(stream, &mut h)?;
            let ts = u32::from_be_bytes([0, h[0], h[1], h[2]]);
            st.msg_len = u32::from_be_bytes([0, h[3], h[4], h[5]]) as usize;
            st.msg_type = h[6];
            st.msg_stream_id = u32::from_le_bytes([h[7], h[8], h[9], h[10]]);
            st.timestamp = ts;
            st.timestamp_delta = 0;
            st.payload.clear();
            ts == 0x00FF_FFFF
        }
        1 => {
            let mut h = [0u8; 7];
            read_exact_rtmp(stream, &mut h)?;
            let delta = u32::from_be_bytes([0, h[0], h[1], h[2]]);
            st.msg_len = u32::from_be_bytes([0, h[3], h[4], h[5]]) as usize;
            st.msg_type = h[6];
            st.timestamp_delta = delta;
            st.payload.clear();
            delta == 0x00FF_FFFF
        }
        2 => {
            let mut h = [0u8; 3];
            read_exact_rtmp(stream, &mut h)?;
            let delta = u32::from_be_bytes([0, h[0], h[1], h[2]]);
            st.timestamp_delta = delta;
            delta == 0x00FF_FFFF
        }
        _ => st.timestamp == 0x00FF_FFFF || st.timestamp_delta == 0x00FF_FFFF,
    };

    if has_ext_ts {
        let mut ext = [0u8; 4];
        read_exact_rtmp(stream, &mut ext)?;
        let v = u32::from_be_bytes(ext);
        if fmt == 0 {
            st.timestamp = v;
        } else {
            st.timestamp_delta = v;
        }
    }

    if st.msg_len > MAX_RTMP_MSG_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "RTMP message exceeds limit",
        ));
    }

    let remaining = st.msg_len.saturating_sub(st.payload.len());
    let to_read = remaining.min(chunk_size);
    if to_read > 0 {
        let old_len = st.payload.len();
        st.payload.resize(old_len + to_read, 0);
        read_exact_rtmp(stream, &mut st.payload[old_len..])?;
    }

    if st.payload.len() >= st.msg_len {
        let payload = std::mem::take(&mut st.payload);
        Ok(Some(RtmpMessage {
            msg_type: st.msg_type,
            payload,
        }))
    } else {
        Ok(None)
    }
}

fn send_rtmp_message<S: Write>(
    stream: &mut S,
    csid: u8,
    msg_type: u8,
    msg_stream_id: u32,
    payload: &[u8],
    chunk_size: usize,
) -> io::Result<()> {
    let mut offset = 0usize;
    let total = payload.len();
    let csid_byte = csid & 0x3F;

    while offset < total || (total == 0 && offset == 0) {
        if offset == 0 {
            let mut hdr = [0u8; 12];
            hdr[0] = csid_byte; // fmt 0
            // timestamp = 0
            hdr[4] = ((total >> 16) & 0xFF) as u8;
            hdr[5] = ((total >> 8) & 0xFF) as u8;
            hdr[6] = (total & 0xFF) as u8;
            hdr[7] = msg_type;
            hdr[8..12].copy_from_slice(&msg_stream_id.to_le_bytes());
            stream.write_all(&hdr)?;
        } else {
            // fmt 3 continuation
            stream.write_all(&[0xC0 | csid_byte])?;
        }
        let end = (offset + chunk_size).min(total);
        if end > offset {
            stream.write_all(&payload[offset..end])?;
        }
        offset = end;
        if total == 0 {
            break;
        }
    }
    stream.flush()
}

fn send_control_u32<S: Write>(
    stream: &mut S,
    msg_type: u8,
    val: u32,
    chunk_size: usize,
) -> io::Result<()> {
    send_rtmp_message(stream, 2, msg_type, 0, &val.to_be_bytes(), chunk_size)
}

fn send_peer_bandwidth<S: Write>(
    stream: &mut S,
    bw: u32,
    limit_type: u8,
    chunk_size: usize,
) -> io::Result<()> {
    let mut body = [0u8; 5];
    body[0..4].copy_from_slice(&bw.to_be_bytes());
    body[4] = limit_type;
    send_rtmp_message(stream, 2, 6, 0, &body, chunk_size)
}

fn send_user_control_stream_begin<S: Write>(
    stream: &mut S,
    stream_id: u32,
    chunk_size: usize,
) -> io::Result<()> {
    let mut body = [0u8; 6];
    body[0..2].copy_from_slice(&0u16.to_be_bytes()); // StreamBegin = 0
    body[2..6].copy_from_slice(&stream_id.to_be_bytes());
    send_rtmp_message(stream, 2, 4, 0, &body, chunk_size)
}

// --- Minimal AMF0 Encoder / Command Parser ---

fn amf0_write_string(out: &mut Vec<u8>, s: &str) {
    out.push(0x02);
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn amf0_write_number(out: &mut Vec<u8>, n: f64) {
    out.push(0x00);
    out.extend_from_slice(&n.to_be_bytes());
}

fn amf0_write_null(out: &mut Vec<u8>) {
    out.push(0x05);
}

fn amf0_write_prop_str(out: &mut Vec<u8>, k: &str, v: &str) {
    out.extend_from_slice(&(k.len() as u16).to_be_bytes());
    out.extend_from_slice(k.as_bytes());
    amf0_write_string(out, v);
}

fn amf0_write_prop_num(out: &mut Vec<u8>, k: &str, v: f64) {
    out.extend_from_slice(&(k.len() as u16).to_be_bytes());
    out.extend_from_slice(k.as_bytes());
    amf0_write_number(out, v);
}

fn amf0_end_object(out: &mut Vec<u8>) {
    out.extend_from_slice(&[0x00, 0x00, 0x09]);
}

pub fn parse_amf0_command(data: &[u8]) -> Option<(String, f64)> {
    if data.len() < 3 || data[0] != 0x02 {
        return None;
    }
    let slen = u16::from_be_bytes([data[1], data[2]]) as usize;
    let end = 3 + slen;
    if end > data.len() {
        return None;
    }
    let name = std::str::from_utf8(&data[3..end]).ok()?.to_owned();
    let tx_id = if end + 9 <= data.len() && data[end] == 0x00 {
        f64::from_be_bytes(data[end + 1..end + 9].try_into().ok()?)
    } else {
        0.0
    };
    Some((name, tx_id))
}

fn build_connect_result(tx_id: f64) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    amf0_write_string(&mut out, "_result");
    amf0_write_number(&mut out, tx_id);
    // Properties object
    out.push(0x03);
    amf0_write_prop_str(&mut out, "fmsVer", "FMS/3,5,7,7009");
    amf0_write_prop_num(&mut out, "capabilities", 31.0);
    amf0_end_object(&mut out);
    // Information object
    out.push(0x03);
    amf0_write_prop_str(&mut out, "level", "status");
    amf0_write_prop_str(&mut out, "code", "NetConnection.Connect.Success");
    amf0_write_prop_str(&mut out, "description", "Connection succeeded.");
    amf0_write_prop_num(&mut out, "objectEncoding", 0.0);
    amf0_end_object(&mut out);
    out
}

fn build_simple_result(tx_id: f64, val: Option<f64>) -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    amf0_write_string(&mut out, "_result");
    amf0_write_number(&mut out, tx_id);
    amf0_write_null(&mut out);
    match val {
        Some(n) => amf0_write_number(&mut out, n),
        None => amf0_write_null(&mut out),
    }
    out
}

fn build_on_status(level: &str, code: &str, desc: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(96);
    amf0_write_string(&mut out, "onStatus");
    amf0_write_number(&mut out, 0.0);
    amf0_write_null(&mut out);
    out.push(0x03);
    amf0_write_prop_str(&mut out, "level", level);
    amf0_write_prop_str(&mut out, "code", code);
    amf0_write_prop_str(&mut out, "description", desc);
    amf0_end_object(&mut out);
    out
}

// --- FLV H.264 (AVC) → Annex-B Conversion ---

#[derive(Clone, Debug)]
pub struct AvcConfig {
    pub nalu_len_size: usize,
    pub sps_pps_annex_b: Vec<u8>,
}

/// Parses an FLV video tag payload (codec ID 7 = AVC/H.264) into an Annex-B H.264 byte stream.
pub fn handle_flv_video_tag(payload: &[u8], cfg: &mut Option<AvcConfig>) -> Option<Vec<u8>> {
    if payload.len() < 5 {
        return None;
    }
    let first = payload[0];
    // Reject Enhanced RTMP non-AVC for now if isExHeader is set unless FourCC is avc1
    if (first & 0x80) != 0 {
        if payload.len() < 5 || &payload[1..5] != b"avc1" {
            return None;
        }
        let pkt_type = first & 0x0F;
        let is_keyframe = ((first >> 4) & 0x07) == 1;
        if pkt_type == 0 {
            let parsed = parse_avc_decoder_config(&payload[5..])?;
            let out = parsed.sps_pps_annex_b.clone();
            *cfg = Some(parsed);
            return Some(out);
        } else if pkt_type == 1 || pkt_type == 3 {
            let offset = if pkt_type == 1 { 8 } else { 5 };
            if payload.len() <= offset {
                return None;
            }
            let c = cfg.as_ref()?;
            return convert_avcc_to_annex_b(&payload[offset..], c, is_keyframe);
        }
        return None;
    }

    let frame_type = (first >> 4) & 0x0F;
    let codec_id = first & 0x0F;
    if codec_id != 7 {
        return None;
    }
    let avc_packet_type = payload[1];
    // Bytes 2..5 = composition time offset (24-bit signed)
    match avc_packet_type {
        0 => {
            let parsed = parse_avc_decoder_config(&payload[5..])?;
            let out = parsed.sps_pps_annex_b.clone();
            *cfg = Some(parsed);
            Some(out)
        }
        1 => {
            let c = cfg.as_ref()?;
            let is_keyframe = frame_type == 1;
            convert_avcc_to_annex_b(&payload[5..], c, is_keyframe)
        }
        _ => None,
    }
}

pub fn parse_avc_decoder_config(data: &[u8]) -> Option<AvcConfig> {
    if data.len() < 7 {
        return None;
    }
    let nalu_len_size = ((data[4] & 0x03) as usize) + 1;
    let num_sps = (data[5] & 0x1F) as usize;
    let mut pos = 6usize;
    let mut sps_pps = Vec::new();

    for _ in 0..num_sps {
        if pos + 2 > data.len() {
            return None;
        }
        let len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        if pos + len > data.len() {
            return None;
        }
        sps_pps.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        sps_pps.extend_from_slice(&data[pos..pos + len]);
        pos += len;
    }

    if pos >= data.len() {
        return None;
    }
    let num_pps = data[pos] as usize;
    pos += 1;
    for _ in 0..num_pps {
        if pos + 2 > data.len() {
            return None;
        }
        let len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        if pos + len > data.len() {
            return None;
        }
        sps_pps.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        sps_pps.extend_from_slice(&data[pos..pos + len]);
        pos += len;
    }

    if sps_pps.is_empty() {
        return None;
    }
    Some(AvcConfig {
        nalu_len_size,
        sps_pps_annex_b: sps_pps,
    })
}

fn convert_avcc_to_annex_b(data: &[u8], cfg: &AvcConfig, is_keyframe: bool) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() + cfg.sps_pps_annex_b.len() + 16);
    if is_keyframe {
        out.extend_from_slice(&cfg.sps_pps_annex_b);
    }
    let mut pos = 0usize;
    let lsz = cfg.nalu_len_size;
    while pos + lsz <= data.len() {
        let mut nalu_len = 0usize;
        for &b in &data[pos..pos + lsz] {
            nalu_len = (nalu_len << 8) | (b as usize);
        }
        pos += lsz;
        if nalu_len == 0 || pos + nalu_len > data.len() {
            break;
        }
        out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        out.extend_from_slice(&data[pos..pos + nalu_len]);
        pos += nalu_len;
    }
    if out.is_empty() { None } else { Some(out) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_amf0_command_and_builds_valid_replies() {
        let mut req = Vec::new();
        amf0_write_string(&mut req, "connect");
        amf0_write_number(&mut req, 1.0);
        let (cmd, tx) = parse_amf0_command(&req).expect("parse connect");
        assert_eq!(cmd, "connect");
        assert_eq!(tx, 1.0);

        let reply = build_connect_result(1.0);
        let (r_cmd, r_tx) = parse_amf0_command(&reply).expect("parse result");
        assert_eq!(r_cmd, "_result");
        assert_eq!(r_tx, 1.0);
    }

    #[test]
    fn converts_flv_avc_config_and_nalu_to_annex_b() {
        // FLV keyframe AVC sequence header with 1 SPS (0x67, 0x42) and 1 PPS (0x68, 0xCE)
        let seq_hdr = vec![
            0x17, 0x00, 0x00, 0x00, 0x00, // keyframe+AVC, seq hdr, cts=0
            0x01, 0x42, 0x00, 0x1E, 0xFF, // version, profile, compat, level, lenSize=4
            0xE1, 0x00, 0x02, 0x67, 0x42, // 1 SPS
            0x01, 0x00, 0x02, 0x68, 0xCE, // 1 PPS
        ];
        let mut cfg = None;
        let sps_pps = handle_flv_video_tag(&seq_hdr, &mut cfg).expect("sps/pps");
        assert_eq!(
            sps_pps,
            vec![0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xCE]
        );

        // FLV IDR slice NALU (4-byte length = 3, payload = [0x65, 0x88, 0x84])
        let idr = vec![
            0x17, 0x01, 0x00, 0x00, 0x00, // keyframe+AVC, NALU, cts=0
            0x00, 0x00, 0x00, 0x03, 0x65, 0x88, 0x84,
        ];
        let annex_b = handle_flv_video_tag(&idr, &mut cfg).expect("idr annex b");
        assert!(annex_b.starts_with(&sps_pps));
        assert!(annex_b.ends_with(&[0, 0, 0, 1, 0x65, 0x88, 0x84]));
    }
}
