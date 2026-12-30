//! User-private IPC server & client for remote-controlling a running LeCam studio instance
//! (Stream Deck, Hyprland/Sway keybinds, Waybar modules, PowerShell/AutoHotkey, shell scripts).
//!
//! - **Linux & macOS (`cfg(unix)`)**: User-private `0600` Unix domain socket.
//! - **Windows (`cfg(not(unix))`)**: Named Pipe seam (`\\.\pipe\lecam-ctl`, Track 1 Sprint W1).

use std::path::{Path, PathBuf};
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
use anyhow::{Result, bail};
use crossbeam_channel::Sender;
#[cfg(unix)]
use crossbeam_channel::bounded;
use serde::{Deserialize, Serialize};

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

#[cfg(not(unix))]
pub struct IpcServer {
    socket_path: PathBuf,
}

#[cfg(not(unix))]
impl IpcServer {
    pub fn start(_socket_path: PathBuf, _cmd_tx: Sender<Command>) -> Result<Self> {
        bail!("Windows Named Pipe IPC server is scheduled for Sprint W1")
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

#[cfg(not(unix))]
pub fn send_ipc_request(_socket_path: &Path, _req: &IpcRequest) -> Result<IpcResponse> {
    bail!("Windows Named Pipe IPC client is scheduled for Sprint W1")
}
