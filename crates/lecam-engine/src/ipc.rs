//! User-private IPC server & client for remote-controlling a running LeCam studio instance
//! (Stream Deck, Hyprland/Sway keybinds, Waybar modules, PowerShell/AutoHotkey, shell scripts).
//!
//! - **Linux & macOS (`cfg(unix)`)**: User-private `0600` Unix domain socket.
//! - **Windows (`cfg(target_os = "windows")`)**: Local-only Named Pipe (`\\.\pipe\lecam-ctl`).

#[cfg(not(target_os = "windows"))]
use std::path::Path;
use std::path::PathBuf;
#[cfg(unix)]
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[cfg(unix)]
use anyhow::Context;
#[cfg(not(target_os = "windows"))]
use anyhow::{Result, bail};
#[cfg(not(target_os = "windows"))]
use crossbeam_channel::Sender;
#[cfg(unix)]
use crossbeam_channel::bounded;
use serde::{Deserialize, Serialize};

#[cfg(not(target_os = "windows"))]
use crate::Command;

/// Resolves the canonical per-user IPC endpoint path.
pub fn default_ipc_socket_path() -> PathBuf {
    #[cfg(unix)]
    {
        if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR")
            && !dir.trim().is_empty()
        {
            return PathBuf::from(dir).join("lecam.sock");
        }
        // SAFETY: `getuid` has no preconditions and always succeeds on Unix.
        let uid = unsafe { libc::getuid() };
        std::env::temp_dir().join(format!("lecam-{uid}.sock"))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(r"\\.\pipe\lecam-ctl")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectToggleMode {
    On,
    Off,
    Toggle,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    Status,
    Snapshot,
    ToggleRecord,
    RecordStart,
    RecordStop,
    RecordPause {
        paused: bool,
    },
    ToggleVcam,
    VcamPause {
        paused: bool,
    },
    ApplyPreset {
        preset_id: String,
    },
    ActivateProfile {
        profile_id: Option<String>,
    },
    EffectState {
        effect_id: String,
        mode: EffectToggleMode,
    },
    AutoFrame {
        mode: EffectToggleMode,
    },
    CameraRelease,
    CameraReconnect,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcEffectSummary {
    pub id: String,
    pub name: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IpcStatus {
    pub socket_path: String,
    pub camera_connected: bool,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    pub device_backend: Option<String>,
    pub active_format: Option<String>,
    pub capture_fps: f32,
    pub output_fps: f32,
    pub latency_ms: f32,
    pub gpu_ms: f32,
    pub recording_active: bool,
    pub recording_paused: bool,
    pub recording_elapsed_ms: u64,
    pub vcam_pipewire_active: bool,
    pub vcam_loopback_active: Option<String>,
    pub vcam_paused: bool,
    pub active_preset: Option<String>,
    pub active_profile: Option<String>,
    pub auto_frame_enabled: bool,
    pub effects: Vec<IpcEffectSummary>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<IpcStatus>,
}

impl IpcResponse {
    pub fn ok_msg(msg: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: Some(msg.into()),
            status: None,
        }
    }

    pub fn ok_status(status: IpcStatus) -> Self {
        Self {
            ok: true,
            message: None,
            status: Some(status),
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: Some(msg.into()),
            status: None,
        }
    }
}

/// Live IPC listener (`0600` Unix domain socket on Linux/macOS; Named Pipe seam on Windows).
#[cfg(unix)]
pub struct IpcServer {
    socket_path: PathBuf,
    stop_flag: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

#[cfg(unix)]
impl IpcServer {
    pub fn start(socket_path: PathBuf, cmd_tx: Sender<Command>) -> Result<Self> {
        if let Some(parent) = socket_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed creating IPC parent dir {}", parent.display()))?;
        }

        if socket_path.exists() {
            match UnixStream::connect(&socket_path) {
                Ok(_) => {
                    bail!(
                        "Another LeCam instance is already listening on {}",
                        socket_path.display()
                    );
                }
                Err(_) => {
                    // Stale socket from a crashed/killed instance — safe to remove.
                    let _ = fs::remove_file(&socket_path);
                }
            }
        }

        let listener = UnixListener::bind(&socket_path)
            .with_context(|| format!("failed binding IPC socket {}", socket_path.display()))?;
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600)).with_context(
            || {
                format!(
                    "failed setting 0600 permissions on {}",
                    socket_path.display()
                )
            },
        )?;
        listener
            .set_nonblocking(true)
            .context("failed setting IPC listener non-blocking")?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop_flag);
        let path_for_log = socket_path.clone();

        let join = thread::Builder::new()
            .name("lecam-ipc".to_owned())
            .spawn(move || {
                tracing::info!("IPC socket listening on {}", path_for_log.display());
                while !stop_bg.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            handle_client_stream(stream, &cmd_tx);
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(35));
                        }
                        Err(err) => {
                            tracing::debug!("IPC accept error: {err}");
                            thread::sleep(Duration::from_millis(80));
                        }
                    }
                }
            })
            .context("failed spawning lecam-ipc thread")?;

        Ok(Self {
            socket_path,
            stop_flag,
            join: Some(join),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

#[cfg(unix)]
impl Drop for IpcServer {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

#[cfg(unix)]
fn handle_client_stream(mut stream: UnixStream, cmd_tx: &Sender<Command>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let mut line = String::new();
    let read_res = {
        let mut reader = BufReader::new(&stream);
        reader.read_line(&mut line)
    };
    let response = match read_res {
        Ok(0) => return,
        Ok(_) => match serde_json::from_str::<IpcRequest>(line.trim()) {
            Ok(req) => {
                let (reply_tx, reply_rx) = bounded::<IpcResponse>(1);
                if cmd_tx.send(Command::IpcRequest { req, reply_tx }).is_err() {
                    IpcResponse::err("LeCam engine is shutting down")
                } else {
                    reply_rx
                        .recv_timeout(Duration::from_secs(3))
                        .unwrap_or_else(|_| IpcResponse::err("Timed out waiting for LeCam engine"))
                }
            }
            Err(err) => IpcResponse::err(format!("Invalid IPC request JSON: {err}")),
        },
        Err(err) => IpcResponse::err(format!("Failed reading IPC request: {err}")),
    };

    if let Ok(mut json) = serde_json::to_string(&response) {
        json.push('\n');
        let _ = stream.write_all(json.as_bytes());
        let _ = stream.flush();
    }
}

/// Sends a single JSON request to a running LeCam instance over its Unix socket.
#[cfg(unix)]
pub fn send_ipc_request(socket_path: &Path, req: &IpcRequest) -> Result<IpcResponse> {
    let mut stream = UnixStream::connect(socket_path).with_context(|| {
        format!(
            "Could not connect to LeCam IPC socket at {} (is LeCam running?)",
            socket_path.display()
        )
    })?;
    stream.set_read_timeout(Some(Duration::from_secs(4)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;

    let mut payload = serde_json::to_string(req)?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;

    let mut line = String::new();
    let mut reader = BufReader::new(&stream);
    reader
        .read_line(&mut line)
        .context("Failed reading response from LeCam IPC socket")?;
    if line.trim().is_empty() {
        bail!("LeCam closed IPC connection without a response");
    }
    serde_json::from_str(line.trim()).context("Failed decoding LeCam IPC response JSON")
}

#[cfg(target_os = "windows")]
mod win_pipe {
    use std::{
        ffi::OsStr,
        os::windows::ffi::OsStrExt,
        path::{Path, PathBuf},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread::{self, JoinHandle},
        time::Duration,
    };

    use anyhow::{Context, Result, bail};
    use crossbeam_channel::{Sender, bounded};
    use windows::{
        Win32::{
            Foundation::{
                CloseHandle, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError,
                HANDLE, INVALID_HANDLE_VALUE,
            },
            Storage::FileSystem::{
                CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, FlushFileBuffers,
                OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
            },
            System::Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
                PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
            },
        },
        core::PCWSTR,
    };

    use super::{IpcRequest, IpcResponse};
    use crate::Command;

    fn to_pipe_name(path: &Path) -> String {
        let s = path.to_string_lossy();
        if s.starts_with(r"\\.\pipe\") {
            s.into_owned()
        } else {
            let safe: String = s
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            format!(r"\\.\pipe\lecam-{safe}")
        }
    }

    fn widen(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub struct IpcServer {
        socket_path: PathBuf,
        pipe_name: String,
        stop_flag: Arc<AtomicBool>,
        join: Option<JoinHandle<()>>,
    }

    impl IpcServer {
        pub fn start(socket_path: PathBuf, cmd_tx: Sender<Command>) -> Result<Self> {
            let pipe_name = to_pipe_name(&socket_path);
            let pipe_w = widen(&pipe_name);
            let first = create_pipe_instance(&pipe_w)?;

            // Send raw handle value into the accept thread (Win32 HANDLEs are process-wide).
            let first_raw = first.0 as usize;
            let stop_flag = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop_flag);
            let name_bg = pipe_name.clone();

            let join = thread::Builder::new()
                .name("lecam-ipc-pipe".to_owned())
                .spawn(move || {
                    tracing::info!("Windows Named Pipe IPC listening on {name_bg}");
                    let pipe_w = widen(&name_bg);
                    let mut current = HANDLE(first_raw as *mut _);
                    loop {
                        let connected = unsafe { ConnectNamedPipe(current, None) };
                        let ok =
                            connected.is_ok() || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;

                        if stop_bg.load(Ordering::Acquire) {
                            unsafe {
                                let _ = DisconnectNamedPipe(current);
                                let _ = CloseHandle(current);
                            }
                            break;
                        }

                        if ok {
                            handle_pipe_client(current, &cmd_tx);
                        }
                        unsafe {
                            let _ = DisconnectNamedPipe(current);
                            let _ = CloseHandle(current);
                        }
                        if stop_bg.load(Ordering::Acquire) {
                            break;
                        }
                        match create_pipe_instance(&pipe_w) {
                            Ok(next) => current = next,
                            Err(err) => {
                                tracing::warn!("Failed recreating Windows IPC pipe: {err}");
                                thread::sleep(Duration::from_millis(100));
                                match create_pipe_instance(&pipe_w) {
                                    Ok(next) => current = next,
                                    Err(_) => break,
                                }
                            }
                        }
                    }
                })
                .context("failed spawning Windows IPC pipe thread")?;

            Ok(Self {
                socket_path,
                pipe_name,
                stop_flag,
                join: Some(join),
            })
        }

        pub fn socket_path(&self) -> &Path {
            &self.socket_path
        }
    }

    impl Drop for IpcServer {
        fn drop(&mut self) {
            self.stop_flag.store(true, Ordering::Release);
            // Wake blocking ConnectNamedPipe cleanly by opening and closing a dummy client handle.
            let w = widen(&self.pipe_name);
            if let Ok(h) = unsafe {
                CreateFileW(
                    PCWSTR(w.as_ptr()),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_MODE(0),
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    None,
                )
            } && h != INVALID_HANDLE_VALUE
            {
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }

    fn create_pipe_instance(pipe_w: &[u16]) -> Result<HANDLE> {
        let h = unsafe {
            CreateNamedPipeW(
                PCWSTR(pipe_w.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                4,
                8192,
                8192,
                2000,
                None,
            )
        };
        if h == INVALID_HANDLE_VALUE {
            bail!("CreateNamedPipeW failed: {:?}", unsafe { GetLastError() });
        }
        Ok(h)
    }

    fn read_line_from_handle(h: HANDLE) -> Result<String> {
        let mut out = Vec::with_capacity(256);
        let mut chunk = [0u8; 512];
        loop {
            let mut n = 0u32;
            let res = unsafe { ReadFile(h, Some(&mut chunk), Some(&mut n), None) };
            if n > 0 {
                out.extend_from_slice(&chunk[..n as usize]);
                if out.contains(&b'\n') || out.len() >= 64 * 1024 {
                    break;
                }
            }
            if res.is_err() || n == 0 {
                break;
            }
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    fn handle_pipe_client(h: HANDLE, cmd_tx: &Sender<Command>) {
        let line = match read_line_from_handle(h) {
            Ok(s) if !s.trim().is_empty() => s,
            _ => return,
        };
        let response = match serde_json::from_str::<IpcRequest>(line.trim()) {
            Ok(req) => {
                let (reply_tx, reply_rx) = bounded::<IpcResponse>(1);
                if cmd_tx.send(Command::IpcRequest { req, reply_tx }).is_err() {
                    IpcResponse::err("LeCam engine is shutting down")
                } else {
                    reply_rx
                        .recv_timeout(Duration::from_secs(3))
                        .unwrap_or_else(|_| IpcResponse::err("Timed out waiting for LeCam engine"))
                }
            }
            Err(err) => IpcResponse::err(format!("Invalid IPC request JSON: {err}")),
        };
        if let Ok(mut json) = serde_json::to_string(&response) {
            json.push('\n');
            let mut written = 0u32;
            let _ = unsafe { WriteFile(h, Some(json.as_bytes()), Some(&mut written), None) };
            let _ = unsafe { FlushFileBuffers(h) };
        }
    }

    pub fn send_ipc_request(socket_path: &Path, req: &IpcRequest) -> Result<IpcResponse> {
        let pipe_name = to_pipe_name(socket_path);
        let pipe_w = widen(&pipe_name);
        let h = unsafe {
            CreateFileW(
                PCWSTR(pipe_w.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        }
        .with_context(|| {
            format!("Could not connect to LeCam Named Pipe at {pipe_name} (is LeCam running?)")
        })?;
        if h == INVALID_HANDLE_VALUE {
            bail!("Could not connect to LeCam Named Pipe at {pipe_name}");
        }

        let mut payload = serde_json::to_string(req)?;
        payload.push('\n');
        let mut written = 0u32;
        let write_res = unsafe { WriteFile(h, Some(payload.as_bytes()), Some(&mut written), None) };
        if let Err(err) = write_res {
            unsafe {
                let _ = CloseHandle(h);
            }
            bail!("Failed writing to LeCam Named Pipe: {err}");
        }
        let line = read_line_from_handle(h);
        unsafe {
            let _ = CloseHandle(h);
        }
        let line = line?;
        if line.trim().is_empty() {
            bail!("LeCam closed Named Pipe without a response");
        }
        serde_json::from_str(line.trim()).context("Failed decoding LeCam IPC response JSON")
    }
}

#[cfg(target_os = "windows")]
pub use win_pipe::{IpcServer, send_ipc_request};

#[cfg(not(any(unix, target_os = "windows")))]
pub struct IpcServer {
    socket_path: PathBuf,
}

#[cfg(not(any(unix, target_os = "windows")))]
impl IpcServer {
    pub fn start(_socket_path: PathBuf, _cmd_tx: Sender<Command>) -> Result<Self> {
        bail!("IPC server is unsupported on this target")
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

#[cfg(not(any(unix, target_os = "windows")))]
pub fn send_ipc_request(_socket_path: &Path, _req: &IpcRequest) -> Result<IpcResponse> {
    bail!("IPC client is unsupported on this target")
}
