//! Zero-app QR Phone Link capture server (dual HTTP + HTTPS/TLS + RFC 6455 WebSocket on one port).
//!
//! - Serves `assets/phone_link.html` over `https://<lan-ip>:<port>` (using a locally generated
//!   self-signed SAN certificate via `openssl` + `rustls`) so iOS Safari & Android Chrome unlock
//!   `getUserMedia()` over Wi-Fi.
//! - Simultaneously accepts plain `http://127.0.0.1:<port>` on the **same port** (auto-detected via
//!   first-byte TLS `0x16` peek) for Android USB `adb reverse` with zero certificate warning.
//! - Receives binary JPEG frames over WebSocket (`/ws`), sends a 1-byte backpressure ACK (`0x01`),
//!   and feeds frames directly into LeCam's SIMD `turbojpeg` GPU pipeline.

use std::{
    fs,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket},
    path::{Path, PathBuf},
    process::Command as ProcessCommand,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use crossbeam_channel::{Receiver, Sender, bounded};
use lecam_core::{
    BackendKind, ColorInfo, ControlDesc, DeviceId, DeviceInfo, FormatCaps, Fraction, Frame,
    FrameFormat, FramePool, PhoneLinkState, PixelFormat, SizeCaps,
};
use parking_lot::Mutex;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};

use crate::{
    CaptureDevice, CaptureEvent, FrameSink, StreamHandle,
    network::{monotonic_now, parse_jpeg_dimensions},
};

pub const PHONE_LINK_DEVICE_ID: &str = "phone://link";
const PHONE_LINK_HTML: &str = include_str!("../../../assets/phone_link.html");
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_WS_FRAME_BYTES: usize = 8 * 1024 * 1024;

pub fn phone_link_device_info(url_hint: Option<&str>) -> DeviceInfo {
    DeviceInfo {
        id: DeviceId::new(PHONE_LINK_DEVICE_ID),
        path: url_hint.unwrap_or("phone://link").to_owned(),
        name: "Phone Camera (QR)".to_owned(),
        driver: "lecam-phone-link".to_owned(),
        bus_info: "lan-or-usb-ws".to_owned(),
        driver_version: env!("CARGO_PKG_VERSION").to_owned(),
        capabilities: vec!["VIDEO_CAPTURE".to_owned(), "PHONE_LINK".to_owned()],
        usb_vendor_id: None,
        usb_product_id: None,
        serial: None,
        media_node: None,
        backend: BackendKind::PhoneLink,
        is_loopback: false,
    }
}

/// Shared latest-frame hub connecting the on-demand `PhoneLinkServer` to `PhoneLinkDevice`.
#[derive(Clone)]
pub struct PhoneLinkHub {
    inner: Arc<PhoneLinkHubInner>,
}

struct PhoneLinkHubInner {
    frame_tx: Sender<Vec<u8>>,
    frame_rx: Receiver<Vec<u8>>,
    connected_clients: AtomicU32,
    frames_received: AtomicU64,
    active_url: Mutex<Option<String>>,
}

impl PhoneLinkHub {
    pub fn new() -> Self {
        // Strict single-slot latest-wins channel: zero multi-frame queue latency.
        let (frame_tx, frame_rx) = bounded(1);
        Self {
            inner: Arc::new(PhoneLinkHubInner {
                frame_tx,
                frame_rx,
                connected_clients: AtomicU32::new(0),
                frames_received: AtomicU64::new(0),
                active_url: Mutex::new(None),
            }),
        }
    }

    pub fn push_jpeg_frame(&self, jpeg: Vec<u8>) {
        // Drop oldest frame if consumer is behind (latest-wins, zero queue lag)
        while self.inner.frame_tx.is_full() {
            let _ = self.inner.frame_rx.try_recv();
        }
        if self.inner.frame_tx.try_send(jpeg).is_ok() {
            self.inner.frames_received.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn connected_clients(&self) -> u32 {
        self.inner.connected_clients.load(Ordering::Acquire)
    }

    pub fn frames_received(&self) -> u64 {
        self.inner.frames_received.load(Ordering::Acquire)
    }

    pub fn open_device(&self) -> PhoneLinkDevice {
        let url = self.inner.active_url.lock().clone();
        PhoneLinkDevice {
            hub: self.clone(),
            info: phone_link_device_info(url.as_deref()),
            pool: FramePool::new(4),
        }
    }
}

impl Default for PhoneLinkHub {
    fn default() -> Self {
        Self::new()
    }
}

pub struct PhoneLinkDevice {
    hub: PhoneLinkHub,
    info: DeviceInfo,
    pool: FramePool,
}

impl CaptureDevice for PhoneLinkDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn formats(&self) -> Result<Vec<FormatCaps>> {
        Ok(vec![FormatCaps {
            fourcc: PixelFormat::Mjpeg,
            description: "Phone Link JPEG Stream (native)".to_owned(),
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
        bail!("phone link device has no hardware control {id}")
    }

    fn set_control(&self, id: u32, _value: i64) -> Result<i64> {
        bail!("phone link device has no hardware control {id}")
    }

    fn start(&mut self, fmt: &FrameFormat, sink: FrameSink) -> Result<StreamHandle> {
        let rx = self.hub.inner.frame_rx.clone();
        let pool = self.pool.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let negotiated = *fmt;

        let join = thread::Builder::new()
            .name("lecam-phone-capture".to_owned())
            .spawn(move || {
                let mut seq = 0u64;
                while !stop_worker.load(Ordering::Acquire) {
                    match rx.recv_timeout(Duration::from_millis(120)) {
                        Ok(jpeg) => {
                            let Some((w, h)) = parse_jpeg_dimensions(&jpeg) else {
                                continue;
                            };
                            let buf = pool.acquire_from_slice(&jpeg);
                            let frame = Frame {
                                data: buf,
                                format: FrameFormat {
                                    fourcc: PixelFormat::Mjpeg,
                                    width: w,
                                    height: h,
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
            .context("failed spawning phone capture thread")?;

        Ok(StreamHandle::new(
            negotiated,
            move || {
                stop.store(true, Ordering::Release);
            },
            join,
        ))
    }
}

/// On-demand Phone Link local server. Binds zero ports until `start()` is called and cleans up
/// sockets + `adb reverse` cleanly on `stop()` / `Drop`.
pub struct PhoneLinkServer {
    hub: PhoneLinkHub,
    port: u16,
    lan_ip: Option<Ipv4Addr>,
    tls_enabled: bool,
    usb_reverse_active: bool,
    adb_available: bool,
    tools_dir: PathBuf,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl PhoneLinkServer {
    pub fn start(hub: PhoneLinkHub, tls_dir: &Path, tools_dir: &Path) -> Result<Self> {
        let lan_ip = detect_lan_ipv4();
        let (listener, port) = bind_first_available_port(8765..=8780)?;
        listener
            .set_nonblocking(true)
            .context("failed setting listener nonblocking")?;

        let tls_config = match load_or_generate_tls_config(tls_dir, lan_ip) {
            Ok(cfg) => Some(Arc::new(cfg)),
            Err(err) => {
                tracing::warn!("Phone Link TLS unavailable (falling back to HTTP): {err}");
                None
            }
        };
        let tls_enabled = tls_config.is_some();

        let lan_url = lan_ip.map(|ip| {
            let scheme = if tls_enabled { "https" } else { "http" };
            format!("{scheme}://{ip}:{port}")
        });
        *hub.inner.active_url.lock() = lan_url;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_accept = Arc::clone(&stop);
        let hub_accept = hub.clone();

        let accept_thread = thread::Builder::new()
            .name("lecam-phone-server".to_owned())
            .spawn(move || {
                while !stop_accept.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _peer)) => {
                            let hub_c = hub_accept.clone();
                            let tls_c = tls_config.clone();
                            let stop_c = Arc::clone(&stop_accept);
                            let _ = thread::Builder::new()
                                .name("lecam-phone-conn".to_owned())
                                .spawn(move || {
                                    handle_connection(stream, tls_c, hub_c, stop_c);
                                });
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(50));
                        }
                        Err(e) => {
                            tracing::warn!("Phone Link accept error: {e}");
                            thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
            })
            .context("failed spawning Phone Link accept thread")?;

        let tools_dir_buf = tools_dir.to_path_buf();
        Ok(Self {
            hub,
            port,
            lan_ip,
            tls_enabled,
            usb_reverse_active: false,
            adb_available: is_adb_available_in(Some(&tools_dir_buf)),
            tools_dir: tools_dir_buf,
            stop,
            accept_thread: Some(accept_thread),
        })
    }

    pub fn refresh_adb_availability(&mut self) {
        self.adb_available = is_adb_available_in(Some(&self.tools_dir));
    }

    pub fn set_usb_reverse(&mut self, enable: bool) -> Result<()> {
        let Some(adb_bin) = resolve_adb_binary(Some(&self.tools_dir)) else {
            self.adb_available = false;
            bail!("ADB is not installed yet — click 'Install ADB (1-Click)' below.");
        };
        self.adb_available = true;
        let port_spec = format!("tcp:{}", self.port);
        if enable {
            // Check connected adb devices first so we can target the USB device (-d) cleanly
            // and give actionable messages if USB debugging is unauthorized or unplugged.
            let dev_out = quiet_command(&adb_bin)
                .arg("devices")
                .output()
                .context("failed running `adb devices`")?;
            let dev_stdout = String::from_utf8_lossy(&dev_out.stdout);
            let mut has_authorized = false;
            let mut has_unauthorized = false;
            for line in dev_stdout.lines().skip(1) {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 2 {
                    match parts[1] {
                        "device" => has_authorized = true,
                        "unauthorized" => has_unauthorized = true,
                        _ => {}
                    }
                }
            }
            if !has_authorized {
                if has_unauthorized {
                    bail!(
                        "Android phone is unauthorized — tap 'Allow USB debugging' on your phone screen, then toggle USB mode again."
                    );
                }
                bail!(
                    "No Android USB device detected — plug in your USB cable and enable USB debugging in Developer Options."
                );
            }

            // Try targeting the USB device explicitly (-d) first so wireless adb or emulators
            // don't trigger "more than one device/emulator"; fall back to plain `adb reverse`.
            let out = quiet_command(&adb_bin)
                .args(["-d", "reverse", &port_spec, &port_spec])
                .output()
                .or_else(|_| {
                    quiet_command(&adb_bin)
                        .args(["reverse", &port_spec, &port_spec])
                        .output()
                })
                .context("failed running `adb reverse`")?;
            if !out.status.success() {
                let fallback = quiet_command(&adb_bin)
                    .args(["reverse", &port_spec, &port_spec])
                    .output();
                if let Ok(fb) = fallback
                    && fb.status.success()
                {
                    self.usb_reverse_active = true;
                    return Ok(());
                }
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                bail!("adb reverse failed: {stderr}");
            }
            self.usb_reverse_active = true;
        } else {
            let _ = quiet_command(&adb_bin)
                .args(["-d", "reverse", "--remove", &port_spec])
                .output();
            let _ = quiet_command(&adb_bin)
                .args(["reverse", "--remove", &port_spec])
                .output();
            self.usb_reverse_active = false;
        }
        Ok(())
    }

    pub fn state(&self, last_error: Option<String>) -> PhoneLinkState {
        let lan_url = self.lan_ip.map(|ip| {
            let scheme = if self.tls_enabled { "https" } else { "http" };
            format!("{scheme}://{ip}:{}", self.port)
        });
        // Use `http://localhost:<port>` (always a W3C Secure Context on Android Chrome/Firefox
        // without HTTPS-First redirect issues).
        let usb_url = Some(format!("http://localhost:{}", self.port));
        PhoneLinkState {
            running: true,
            lan_url,
            usb_url,
            tls_enabled: self.tls_enabled,
            port: self.port,
            connected_clients: self.hub.connected_clients(),
            adb_available: self.adb_available,
            usb_reverse_active: self.usb_reverse_active,
            last_error,
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if self.usb_reverse_active {
            let port_spec = format!("tcp:{}", self.port);
            if let Some(adb_bin) = resolve_adb_binary(Some(&self.tools_dir)) {
                let _ = quiet_command(&adb_bin)
                    .args(["reverse", "--remove", &port_spec])
                    .output();
            }
            self.usb_reverse_active = false;
        }
        if let Some(j) = self.accept_thread.take() {
            let _ = j.join();
        }
    }
}

impl Drop for PhoneLinkServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn quiet_command<S: AsRef<std::ffi::OsStr>>(program: S) -> ProcessCommand {
    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let mut cmd = ProcessCommand::new(program);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Resolves an executable `adb` binary from LeCam's local tools cache, `PATH`, or common OS paths.
pub fn resolve_adb_binary(tools_dir: Option<&Path>) -> Option<PathBuf> {
    let exe_name = if cfg!(target_os = "windows") {
        "adb.exe"
    } else {
        "adb"
    };

    if let Some(dir) = tools_dir {
        let bundled = dir.join("platform-tools").join(exe_name);
        if bundled.is_file() {
            return Some(bundled);
        }
    }

    if quiet_command(exe_name)
        .arg("version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return Some(PathBuf::from(exe_name));
    }

    #[cfg(target_os = "windows")]
    {
        let mut candidates = Vec::new();
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let base = PathBuf::from(local);
            candidates.push(
                base.join("Android")
                    .join("Sdk")
                    .join("platform-tools")
                    .join("adb.exe"),
            );
            candidates.push(
                base.join("Microsoft")
                    .join("WinGet")
                    .join("Links")
                    .join("adb.exe"),
            );
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            candidates.push(
                PathBuf::from(profile)
                    .join("scoop")
                    .join("shims")
                    .join("adb.exe"),
            );
        }
        for c in candidates {
            if c.is_file() {
                return Some(c);
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        for p in ["/opt/homebrew/bin/adb", "/usr/local/bin/adb"] {
            let c = PathBuf::from(p);
            if c.is_file() {
                return Some(c);
            }
        }
    }

    None
}

pub fn is_adb_available() -> bool {
    is_adb_available_in(None)
}

pub fn is_adb_available_in(tools_dir: Option<&Path>) -> bool {
    resolve_adb_binary(tools_dir).is_some()
}

/// 1-click installs Google's official standalone Android Platform-Tools (`adb`, ~6 MB) into
/// `tools_dir/platform-tools/` with zero admin privileges or restart required.
pub fn install_adb_platform_tools(tools_dir: &Path) -> Result<PathBuf> {
    if let Some(existing) = resolve_adb_binary(Some(tools_dir)) {
        return Ok(existing);
    }
    fs::create_dir_all(tools_dir)
        .with_context(|| format!("failed creating tools dir {}", tools_dir.display()))?;

    #[cfg(target_os = "windows")]
    {
        let zip_path = tools_dir.join("platform-tools-latest-windows.zip");
        let ps_script = format!(
            "$ProgressPreference = 'SilentlyContinue'; \
             Invoke-WebRequest -UseBasicParsing -Uri 'https://dl.google.com/android/repository/platform-tools-latest-windows.zip' -OutFile '{}'; \
             Expand-Archive -Path '{}' -DestinationPath '{}' -Force; \
             Remove-Item -Force -ErrorAction SilentlyContinue '{}'",
            zip_path.display().to_string().replace('\'', "''"),
            zip_path.display().to_string().replace('\'', "''"),
            tools_dir.display().to_string().replace('\'', "''"),
            zip_path.display().to_string().replace('\'', "''"),
        );
        let out = quiet_command("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &ps_script,
            ])
            .output();
        if let Ok(o) = out
            && o.status.success()
            && let Some(bin) = resolve_adb_binary(Some(tools_dir))
        {
            return Ok(bin);
        }

        // Fallback: try winget if direct Google download was blocked
        let winget_out = quiet_command("winget")
            .args([
                "install",
                "-e",
                "--id",
                "Google.PlatformTools",
                "--accept-source-agreements",
                "--accept-package-agreements",
                "--silent",
            ])
            .output();
        if let Ok(wo) = winget_out
            && wo.status.success()
            && let Some(bin) = resolve_adb_binary(Some(tools_dir))
        {
            return Ok(bin);
        }
        bail!(
            "Failed downloading Android Platform-Tools automatically. Check your internet connection or run `winget install Google.PlatformTools`."
        );
    }

    #[cfg(not(target_os = "windows"))]
    {
        let url = if cfg!(target_os = "macos") {
            "https://dl.google.com/android/repository/platform-tools-latest-darwin.zip"
        } else {
            "https://dl.google.com/android/repository/platform-tools-latest-linux.zip"
        };
        let zip_path = tools_dir.join("platform-tools.zip");
        let dl = quiet_command("curl")
            .args(["-fsSL", url, "-o"])
            .arg(&zip_path)
            .output()
            .context("failed launching `curl` to download Android Platform-Tools")?;
        if !dl.status.success() {
            let _ = fs::remove_file(&zip_path);
            bail!(
                "Failed downloading Android Platform-Tools: {}",
                String::from_utf8_lossy(&dl.stderr).trim()
            );
        }
        let unz = quiet_command("unzip")
            .args(["-oq"])
            .arg(&zip_path)
            .arg("-d")
            .arg(tools_dir)
            .output()
            .context("failed launching `unzip` to extract Android Platform-Tools")?;
        let _ = fs::remove_file(&zip_path);
        if !unz.status.success() {
            bail!(
                "Failed extracting Android Platform-Tools: {}",
                String::from_utf8_lossy(&unz.stderr).trim()
            );
        }
        if let Some(bin) = resolve_adb_binary(Some(tools_dir)) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = fs::metadata(&bin) {
                    let mut perm = meta.permissions();
                    perm.set_mode(0o755);
                    let _ = fs::set_permissions(&bin, perm);
                }
            }
            return Ok(bin);
        }
        bail!("Downloaded Android Platform-Tools, but `adb` binary was not found inside archive");
    }
}

/// Discovers the host's primary non-loopback LAN IPv4 address using a zero-packet UDP route lookup.
pub fn detect_lan_ipv4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    // Connect does not send packets for UDP; kernel selects the outbound LAN interface.
    if sock.connect("192.0.2.1:80").is_err() && sock.connect("8.8.8.8:80").is_err() {
        return None;
    }
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

fn bind_first_available_port(range: std::ops::RangeInclusive<u16>) -> Result<(TcpListener, u16)> {
    for port in range {
        if let Ok(listener) = TcpListener::bind(("0.0.0.0", port)) {
            return Ok((listener, port));
        }
    }
    bail!("No free TCP port available in 8765..=8780 for Phone Link")
}

#[allow(deprecated)]
fn load_or_generate_tls_config(
    tls_dir: &Path,
    lan_ip: Option<Ipv4Addr>,
) -> Result<rustls::ServerConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    fs::create_dir_all(tls_dir)
        .with_context(|| format!("failed creating {}", tls_dir.display()))?;

    let cert_path: PathBuf = tls_dir.join("phone_link_cert.pem");
    let key_path: PathBuf = tls_dir.join("phone_link_key.pem");
    let ip_marker_path: PathBuf = tls_dir.join("phone_link_ip.txt");
    let ip_key = lan_ip
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".to_owned());

    let needs_gen = !cert_path.is_file()
        || !key_path.is_file()
        || fs::read_to_string(&ip_marker_path).ok().as_deref() != Some(ip_key.as_str());

    if needs_gen {
        let (cert_pem, key_pem) = crate::self_signed_cert::generate_self_signed_cert_pem(lan_ip)
            .context("failed generating pure-Rust Phone Link TLS certificate")?;
        fs::write(&cert_path, cert_pem)
            .with_context(|| format!("failed writing {}", cert_path.display()))?;
        fs::write(&key_path, key_pem)
            .with_context(|| format!("failed writing {}", key_path.display()))?;
        let _ = fs::write(&ip_marker_path, &ip_key);
    }

    let cert = CertificateDer::from_pem_file(&cert_path)
        .map_err(|e| anyhow!("failed reading TLS cert {}: {e}", cert_path.display()))?;
    let key = PrivateKeyDer::from_pem_file(&key_path)
        .map_err(|e| anyhow!("failed reading TLS key {}: {e}", key_path.display()))?;

    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("failed configuring TLS protocol versions")?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .context("failed building rustls ServerConfig")?;
    Ok(cfg)
}

fn handle_connection(
    stream: TcpStream,
    tls_cfg: Option<Arc<rustls::ServerConfig>>,
    hub: PhoneLinkHub,
    stop: Arc<AtomicBool>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    // Peek first byte: 0x16 = TLS ClientHello record; otherwise treat as plain HTTP (USB localhost)
    let mut first = [0u8; 1];
    let n = match stream.peek(&mut first) {
        Ok(n) => n,
        Err(_) => return,
    };
    if n == 0 {
        return;
    }

    if first[0] == 0x16
        && let Some(cfg) = tls_cfg
    {
        let Ok(conn) = rustls::ServerConnection::new(cfg) else {
            return;
        };
        let mut tls_stream = rustls::StreamOwned::new(conn, stream);
        serve_http_or_ws(&mut tls_stream, &hub, &stop);
    } else {
        let mut tcp = stream;
        serve_http_or_ws(&mut tcp, &hub, &stop);
    }
}

fn serve_http_or_ws<S: Read + Write>(stream: &mut S, hub: &PhoneLinkHub, stop: &AtomicBool) {
    let Some(req) = read_http_request(stream) else {
        return;
    };

    let mut lines = req.lines();
    let Some(req_line) = lines.next() else {
        return;
    };
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");
    if method != "GET" {
        let _ = write_http_response(stream, "405 Method Not Allowed", "text/plain", b"GET only");
        return;
    }

    let mut ws_key: Option<String> = None;
    let mut is_upgrade = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("upgrade") && v.trim().eq_ignore_ascii_case("websocket") {
                is_upgrade = true;
            } else if k.eq_ignore_ascii_case("sec-websocket-key") {
                ws_key = Some(v.trim().to_owned());
            }
        }
    }

    if path == "/ws"
        && is_upgrade
        && let Some(key) = ws_key
    {
        let accept = compute_ws_accept(&key);
        let handshake = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        if stream.write_all(handshake.as_bytes()).is_err() || stream.flush().is_err() {
            return;
        }
        run_ws_session(stream, hub, stop);
        return;
    }

    if path == "/" || path.starts_with("/?") || path == "/index.html" {
        let _ = write_http_response(
            stream,
            "200 OK",
            "text/html; charset=utf-8",
            PHONE_LINK_HTML.as_bytes(),
        );
    } else if path == "/health" {
        let _ = write_http_response(stream, "200 OK", "text/plain", b"ok");
    } else {
        let _ = write_http_response(stream, "404 Not Found", "text/plain", b"Not Found");
    }
}

fn read_http_request<S: Read>(stream: &mut S) -> Option<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 512];
    while buf.len() < 16_384 {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                break;
            }
            Err(_) => return None,
        }
    }
    if buf.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn write_http_response<S: Write>(
    stream: &mut S,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> io::Result<()> {
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(hdr.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn run_ws_session<S: Read + Write>(stream: &mut S, hub: &PhoneLinkHub, stop: &AtomicBool) {
    hub.inner.connected_clients.fetch_add(1, Ordering::AcqRel);
    struct Guard<'a>(&'a PhoneLinkHub);
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            self.0
                .inner
                .connected_clients
                .fetch_sub(1, Ordering::AcqRel);
        }
    }
    let _guard = Guard(hub);

    let mut frag_buf: Vec<u8> = Vec::new();
    let mut in_binary = false;

    while !stop.load(Ordering::Acquire) {
        let (fin, opcode, payload) = match read_ws_frame(stream) {
            Ok(f) => f,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        };

        match opcode {
            0x02 => {
                // Binary frame (JPEG)
                if fin {
                    hub.push_jpeg_frame(payload);
                    if write_ws_ack(stream).is_err() {
                        break;
                    }
                    in_binary = false;
                    frag_buf.clear();
                } else {
                    frag_buf.clear();
                    frag_buf.extend_from_slice(&payload);
                    in_binary = true;
                }
            }
            0x00 if in_binary => {
                // Continuation frame
                if frag_buf.len() + payload.len() <= MAX_WS_FRAME_BYTES {
                    frag_buf.extend_from_slice(&payload);
                }
                if fin {
                    hub.push_jpeg_frame(std::mem::take(&mut frag_buf));
                    if write_ws_ack(stream).is_err() {
                        break;
                    }
                    in_binary = false;
                }
            }
            0x08 => {
                // Close
                let _ = stream.write_all(&[0x88, 0x00]);
                let _ = stream.flush();
                break;
            }
            0x09 => {
                // Ping -> Pong
                let len = payload.len().min(125);
                let mut pong = Vec::with_capacity(2 + len);
                pong.push(0x8A);
                pong.push(len as u8);
                pong.extend_from_slice(&payload[..len]);
                if stream.write_all(&pong).is_err() || stream.flush().is_err() {
                    break;
                }
            }
            _ => {}
        }
    }
}

fn write_ws_ack<S: Write>(stream: &mut S) -> io::Result<()> {
    // Unmasked 1-byte binary frame (server -> client) signalling ready for next frame
    stream.write_all(&[0x82, 0x01, 0x01])?;
    stream.flush()
}

fn read_exact_or_timeout<S: Read>(stream: &mut S, buf: &mut [u8]) -> io::Result<()> {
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

fn read_ws_frame<S: Read>(stream: &mut S) -> io::Result<(bool, u8, Vec<u8>)> {
    let mut hdr = [0u8; 2];
    read_exact_or_timeout(stream, &mut hdr)?;

    let fin = (hdr[0] & 0x80) != 0;
    let opcode = hdr[0] & 0x0F;
    let masked = (hdr[1] & 0x80) != 0;
    let mut payload_len = (hdr[1] & 0x7F) as usize;

    if payload_len == 126 {
        let mut ext = [0u8; 2];
        read_exact_or_timeout(stream, &mut ext)?;
        payload_len = u16::from_be_bytes(ext) as usize;
    } else if payload_len == 127 {
        let mut ext = [0u8; 8];
        read_exact_or_timeout(stream, &mut ext)?;
        let len64 = u64::from_be_bytes(ext);
        if len64 > MAX_WS_FRAME_BYTES as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ws frame too big",
            ));
        }
        payload_len = len64 as usize;
    }

    if payload_len > MAX_WS_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ws frame too big",
        ));
    }

    let mut mask_key = [0u8; 4];
    if masked {
        read_exact_or_timeout(stream, &mut mask_key)?;
    }

    let mut payload = vec![0u8; payload_len];
    if payload_len > 0 {
        read_exact_or_timeout(stream, &mut payload)?;
    }
    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask_key[i & 3];
        }
    }

    Ok((fin, opcode, payload))
}

/// Computes `Sec-WebSocket-Accept` per RFC 6455 using pure-Rust SHA-1 (FIPS 180-4).
pub fn compute_ws_accept(client_key: &str) -> String {
    let mut combined = Vec::with_capacity(client_key.len() + WS_GUID.len());
    combined.extend_from_slice(client_key.as_bytes());
    combined.extend_from_slice(WS_GUID.as_bytes());
    let digest = sha1_digest(&combined);
    base64::engine::general_purpose::STANDARD.encode(digest)
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64) * 8;

    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.as_chunks::<64>().0 {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6455_websocket_accept_matches_spec_vector() {
        // RFC 6455 Section 1.3 official test vector
        assert_eq!(
            compute_ws_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn phone_link_hub_and_device_stream_jpeg_frames() {
        let hub = PhoneLinkHub::new();
        let mut dev = hub.open_device();
        let received = Arc::new(AtomicU32::new(0));
        let rec_cb = Arc::clone(&received);

        let fmt = FrameFormat::new(PixelFormat::Mjpeg, 1280, 720, 30);
        let mut handle = dev
            .start(
                &fmt,
                Box::new(move |ev| {
                    if let CaptureEvent::Frame(f) = ev {
                        assert_eq!((f.format.width, f.format.height), (640, 480));
                        rec_cb.fetch_add(1, Ordering::Relaxed);
                    }
                }),
            )
            .expect("start phone device");

        let minimal_jpeg = vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x01, 0xE0, 0x02, 0x80, 0x03, 0x01, 0x11,
            0x00, 0xFF, 0xD9,
        ];
        hub.push_jpeg_frame(minimal_jpeg);
        thread::sleep(Duration::from_millis(80));
        handle.stop();
        assert_eq!(received.load(Ordering::Relaxed), 1);
    }
}
