//! Headless multimedia & GPU engine for LeCam.

pub mod ipc;

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
pub use ipc::{
    EffectToggleMode, IpcEffectSummary, IpcRequest, IpcResponse, IpcServer, IpcStatus,
    default_ipc_socket_path, send_ipc_request,
};
use lecam_ai::{AiWorkerDemand, AiWorkerHandle, AutoFrameTracker};
pub use lecam_ai::{
    SELFIE_SEG_SPEC, ULTRAFACE_SPEC, delete_cached_model, download_and_verify_model, model_spec,
    scan_models_status,
};
use lecam_capture::{
    CaptureBackend, CaptureDevice, CaptureEvent, CompositeCaptureBackend, PHONE_LINK_DEVICE_ID,
    PhoneLinkHub, PhoneLinkServer, RTMP_INGEST_DEVICE_ID, RtmpIngestHub, RtmpIngestServer,
    SCREEN_CAST_DEVICE_ID, StreamHandle, install_adb_platform_tools, is_adb_available_in,
};
use lecam_config::{
    AppSettings, ConfigStore, DeviceConfig, DevicePreset, Profile, default_preset_id_for_profile,
};
use lecam_core::{
    AiModelKind, AiModelsStatus, AudioSourceInfo, AutoFrameConfig, ControlDesc, ControlFlags,
    DeviceId, DeviceInfo, EffectChainSpec, EffectMeta, EffectNodeSpec, FormatCaps, Frame,
    FrameFormat, ModelDownloadState, NetworkCameraSpec, ParamValue, PhoneLinkState, PipelineStats,
    RecordSpec, RecordingState, RtmpIngestState, SW_CTRL_BRIGHTNESS, SW_CTRL_PAN, SW_CTRL_TILT,
    SW_CTRL_WB_TEMP, SW_CTRL_ZOOM, SnapshotSpec, VcamSpec, VcamState, VirtualSourceKind,
    VirtualSourceSpec, choose_preferred_format, is_software_control_id, slugify_control_name,
    sort_preset_controls, validate_network_stream_url,
};
use lecam_gpu::{
    GpuBlitter, GpuInit, GpuProcessor, MjpegDecoder, ProcessRequest, SharedGpuFrame,
    SoftwareControls, UserShaderWatcher, bgra_to_nv12, bgra_to_yuyv, builtin_effects_catalog,
    compute_gray_world_wb_bgra, compute_luma_histogram_bgra, cpu_frame_to_bgra, encode_bgra_png,
    full_effects_catalog, make_studio_reference_frame,
};
use lecam_output::{
    GstRecorder, MacOsVirtualCam, MicLevelMonitor, MicNoiseFilter, PipeWireNegotiatedFormat,
    PipeWireVirtualCam, V4l2LoopbackSink, VideoRecordFrame, WindowsVirtualCam,
    check_v4l2loopback_module, discover_v4l2loopback_devices, enumerate_audio_sources,
    is_windows_vcam_registered, save_snapshot_bgra,
};
use parking_lot::{Mutex, RwLock};

#[derive(Clone)]
pub enum PreviewFrame {
    Gpu {
        frame: SharedGpuFrame,
        blitter: GpuBlitter,
    },
    CpuBgra {
        width: u32,
        height: u32,
        bgra: Arc<Vec<u8>>,
        seq: u64,
    },
}

impl PreviewFrame {
    pub fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Gpu { frame, .. } => (frame.width, frame.height),
            Self::CpuBgra { width, height, .. } => (*width, *height),
        }
    }
}

/// Latest-wins mailbox decoupling high-FPS preview rendering from the UI event bus.
#[derive(Clone)]
pub struct PreviewMailbox {
    latest: Arc<Mutex<Option<PreviewFrame>>>,
    version: Arc<AtomicU64>,
    wake_tx: Sender<()>,
    wake_rx: Receiver<()>,
}

impl PreviewMailbox {
    pub fn new() -> Self {
        let (wake_tx, wake_rx) = bounded(1);
        Self {
            latest: Arc::new(Mutex::new(None)),
            version: Arc::new(AtomicU64::new(0)),
            wake_tx,
            wake_rx,
        }
    }

    pub fn publish(&self, frame: PreviewFrame) {
        *self.latest.lock() = Some(frame);
        self.version.fetch_add(1, Ordering::Release);
        let _ = self.wake_tx.try_send(());
    }

    pub fn take_latest(&self) -> Option<PreviewFrame> {
        self.latest.lock().take()
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    pub fn wake_receiver(&self) -> Receiver<()> {
        self.wake_rx.clone()
    }
}

impl Default for PreviewMailbox {
    fn default() -> Self {
        Self::new()
    }
}

pub enum Command {
    RefreshDevices,
    OpenDevice(DeviceId),
    CloseDevice,
    SetFormat(FrameFormat),
    MeasureActualFps {
        seconds: u32,
    },
    SetControl {
        id: u32,
        value: i64,
    },
    ResetControl {
        id: u32,
    },
    ResetAllControls,
    SavePreset {
        name: String,
    },
    ApplyPreset {
        preset_id: String,
    },
    DeletePreset {
        preset_id: String,
    },
    SaveProfile(Profile),
    ActivateProfile(Option<String>),
    DeleteProfile(String),
    SetEffects(EffectChainSpec),
    ReloadShaders,
    TakeSnapshot(SnapshotSpec),
    StartRecording(RecordSpec),
    PauseRecording(bool),
    StopRecording,
    SetVirtualCam(VcamSpec),
    RefreshLoopbackDevices,
    UpdateRecordSpec(RecordSpec),
    SetMicMonitorActive(bool),
    AddNetworkCamera {
        name: String,
        url: String,
    },
    RemoveNetworkCamera {
        id: String,
    },
    StartPhoneLink,
    StopPhoneLink,
    SetPhoneLinkUsbReverse(bool),
    InstallAdb,
    StartRtmpIngest,
    StopRtmpIngest,
    AddVirtualSource {
        name: String,
        kind: VirtualSourceKind,
    },
    RemoveVirtualSource {
        id: String,
    },
    OpenScreenCast,
    SetZebraEnabled(bool),
    SetHistogramEnabled(bool),
    AutoWhiteBalance,
    GeneratePresetSwatches,
    SetAutoFrame(AutoFrameConfig),
    DownloadAiModel(AiModelKind),
    DeleteAiModel(AiModelKind),
    RefreshAiModels,
    IpcRequest {
        req: IpcRequest,
        reply_tx: Sender<IpcResponse>,
    },
    GpuReset(GpuInit),
    Shutdown,
}

#[derive(Clone, Debug)]
pub struct OpenedEvent {
    pub device: DeviceInfo,
    pub active_format: FrameFormat,
    pub formats: Vec<FormatCaps>,
    pub controls: Vec<ControlDesc>,
    pub presets: Vec<DevicePreset>,
    pub active_preset: Option<String>,
    pub effects: EffectChainSpec,
}

#[derive(Clone, Debug)]
pub enum Event {
    DevicesChanged(Vec<DeviceInfo>),
    Opened(Box<OpenedEvent>),
    Closed,
    FormatChanged(FrameFormat),
    MeasuredFpsResult {
        measured_fps: f32,
        duration_secs: f32,
        frames: u64,
    },
    ControlChanged {
        id: u32,
        value: i64,
        flags: ControlFlags,
    },
    PresetsChanged {
        presets: Vec<DevicePreset>,
        active_preset: Option<String>,
    },
    ProfilesChanged {
        profiles: Vec<Profile>,
        active_profile: Option<String>,
    },
    EffectsCatalogChanged(Vec<EffectMeta>),
    EffectsChainChanged(EffectChainSpec),
    SnapshotCountdown(u32),
    SnapshotSaved(PathBuf),
    RecordingStateChanged(RecordingState),
    RecordingFinished(PathBuf),
    VcamStateChanged(VcamState),
    VcamSpecSynced(VcamSpec),
    AudioSourcesChanged(Vec<AudioSourceInfo>),
    NetworkCamerasChanged(Vec<NetworkCameraSpec>),
    VirtualSourcesChanged(Vec<VirtualSourceSpec>),
    PhoneLinkStateChanged(PhoneLinkState),
    RtmpIngestStateChanged(RtmpIngestState),
    HistogramUpdated(Vec<u8>),
    PresetSwatchesReady(Vec<(String, Vec<u8>)>),
    AiModelsStatusChanged(AiModelsStatus),
    AutoFrameConfigSynced(AutoFrameConfig),
    Stats(PipelineStats),
    InfoMessage(String),
    Error(String),
}

pub struct EngineOptions {
    pub include_synthetic_camera: bool,
    pub config_store: Option<ConfigStore>,
    pub initial_gpu: Option<GpuInit>,
    pub auto_open_first_device: bool,
    pub persist_settings: bool,
    pub enable_ipc: bool,
    pub ipc_socket_path: Option<PathBuf>,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            include_synthetic_camera: false,
            config_store: None,
            initial_gpu: None,
            auto_open_first_device: true,
            persist_settings: true,
            enable_ipc: false,
            ipc_socket_path: None,
        }
    }
}

pub struct EngineHandle {
    cmd_tx: Sender<Command>,
    evt_rx: Receiver<Event>,
    preview: PreviewMailbox,
    ipc_socket_path: Option<PathBuf>,
    _ipc_server: Option<IpcServer>,
    join: Option<JoinHandle<()>>,
}

impl EngineHandle {
    pub fn spawn(opts: EngineOptions) -> Result<Self> {
        let store = match opts.config_store {
            Some(s) => s,
            None => ConfigStore::open()?,
        };
        let (cmd_tx, cmd_rx) = unbounded::<Command>();
        let (evt_tx, evt_rx) = unbounded::<Event>();
        let preview = PreviewMailbox::new();
        let preview_worker = preview.clone();

        let (ipc_server, active_ipc_path) = if opts.enable_ipc {
            let sock_path = opts
                .ipc_socket_path
                .clone()
                .unwrap_or_else(default_ipc_socket_path);
            match IpcServer::start(sock_path.clone(), cmd_tx.clone()) {
                Ok(srv) => (Some(srv), Some(sock_path)),
                Err(err) => {
                    tracing::warn!("IPC remote control disabled: {err}");
                    (None, None)
                }
            }
        } else {
            (None, None)
        };
        let worker_ipc_path = active_ipc_path.clone();

        let join = thread::Builder::new()
            .name("lecam-engine".to_owned())
            .spawn(move || {
                let saved_settings = store.load_settings().unwrap_or_default();
                let network_cameras = Arc::new(RwLock::new(saved_settings.network_cameras));
                let virtual_sources = Arc::new(RwLock::new(saved_settings.virtual_sources));
                let phone_hub = PhoneLinkHub::new();
                let rtmp_hub = RtmpIngestHub::new();
                let backend = Box::new(CompositeCaptureBackend::with_network_and_phone(
                    opts.include_synthetic_camera,
                    Arc::clone(&network_cameras),
                    Arc::clone(&virtual_sources),
                    phone_hub.clone(),
                    rtmp_hub.clone(),
                ));
                let mut worker = EngineWorker::new(
                    backend,
                    store,
                    opts.initial_gpu,
                    opts.auto_open_first_device,
                    opts.persist_settings,
                    worker_ipc_path,
                    cmd_rx,
                    evt_tx,
                    preview_worker,
                    network_cameras,
                    virtual_sources,
                    phone_hub,
                    rtmp_hub,
                );
                worker.run();
            })?;

        Ok(Self {
            cmd_tx,
            evt_rx,
            preview,
            ipc_socket_path: active_ipc_path,
            _ipc_server: ipc_server,
            join: Some(join),
        })
    }

    pub fn ipc_socket_path(&self) -> Option<&std::path::Path> {
        self.ipc_socket_path.as_deref()
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn command_sender(&self) -> Sender<Command> {
        self.cmd_tx.clone()
    }

    pub fn events(&self) -> &Receiver<Event> {
        &self.evt_rx
    }

    pub fn preview_mailbox(&self) -> &PreviewMailbox {
        &self.preview
    }

    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(Command::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct ActiveSession {
    device: Box<dyn CaptureDevice>,
    stream: Option<StreamHandle>,
    active_format: FrameFormat,
    _formats: Vec<FormatCaps>,
    controls: Vec<ControlDesc>,
    sw_controls: SoftwareControls,
    config: DeviceConfig,
}

struct WarmDevice {
    id: DeviceId,
    device: Box<dyn CaptureDevice>,
    parked_at: Instant,
}

struct PendingSnapshots {
    spec: SnapshotSpec,
    remaining_burst: u32,
    trigger_at: Instant,
    last_announced_sec: u32,
}

struct FpsMeasurement {
    started_at: Instant,
    target_duration: Duration,
    frames: u64,
}

struct EngineWorker {
    backend: Box<dyn CaptureBackend>,
    store: ConfigStore,
    persist_settings: bool,
    ipc_socket_path: Option<PathBuf>,
    settings: AppSettings,
    profiles: Vec<Profile>,
    shader_watcher: Option<UserShaderWatcher>,
    last_shader_gen: u64,

    gpu: Option<GpuProcessor>,
    ui_blitter: Option<GpuBlitter>,
    cpu_decoder: MjpegDecoder,
    cpu_bgra_scratch: Vec<u8>,
    nv12_scratch: Vec<u8>,
    yuyv_scratch: Vec<u8>,

    cmd_rx: Receiver<Command>,
    cap_tx: Sender<CaptureEvent>,
    cap_rx: Receiver<CaptureEvent>,
    latest_frame: Arc<Mutex<Option<Frame>>>,
    evt_tx: Sender<Event>,
    preview: PreviewMailbox,

    devices: Vec<DeviceInfo>,
    session: Option<ActiveSession>,
    warm_device: Option<WarmDevice>,
    network_cameras: Arc<RwLock<Vec<NetworkCameraSpec>>>,
    virtual_sources: Arc<RwLock<Vec<VirtualSourceSpec>>>,
    phone_hub: PhoneLinkHub,
    phone_server: Option<PhoneLinkServer>,
    last_phone_clients: u32,
    rtmp_hub: RtmpIngestHub,
    rtmp_server: Option<RtmpIngestServer>,
    last_rtmp_publishers: u32,
    zebra_enabled: bool,
    histogram_enabled: bool,
    last_histogram_at: Instant,
    pending_auto_wb: bool,

    // Decoupled on-demand AI subsystem (zero threads / zero RAM until enabled)
    models_dir: PathBuf,
    ai_status: AiModelsStatus,
    ai_worker: Option<AiWorkerHandle>,
    auto_frame: AutoFrameConfig,
    auto_frame_tracker: AutoFrameTracker,
    ai_dl_tx: Sender<(AiModelKind, std::result::Result<PathBuf, String>)>,
    ai_dl_rx: Receiver<(AiModelKind, std::result::Result<PathBuf, String>)>,
    tools_dir: PathBuf,
    adb_dl_tx: Sender<std::result::Result<PathBuf, String>>,
    adb_dl_rx: Receiver<std::result::Result<PathBuf, String>>,
    adb_installing: bool,

    pending_snap: Option<PendingSnapshots>,
    fps_measure: Option<FpsMeasurement>,
    recorder: Option<GstRecorder>,
    mic_monitor: Option<MicLevelMonitor>,
    mic_monitor_requested: bool,
    vcam_spec: VcamSpec,
    loopback_sink: Option<V4l2LoopbackSink>,
    pw_vcam: Option<PipeWireVirtualCam>,
    win_vcam: Option<WindowsVirtualCam>,
    mac_vcam: Option<MacOsVirtualCam>,
    last_vcam_frame_at: Instant,

    // Per-second rolling stats
    stats_window_start: Instant,
    captured_in_window: u32,
    output_in_window: u32,
    total_dropped: u64,
    ema_decode_ms: f32,
    ema_gpu_ms: f32,
    ema_readback_ms: f32,
    ema_latency_ms: f32,
}

impl EngineWorker {
    #[allow(clippy::too_many_arguments)]
    fn new(
        backend: Box<dyn CaptureBackend>,
        store: ConfigStore,
        initial_gpu: Option<GpuInit>,
        auto_open_first: bool,
        persist_settings: bool,
        ipc_socket_path: Option<PathBuf>,
        cmd_rx: Receiver<Command>,
        evt_tx: Sender<Event>,
        preview: PreviewMailbox,
        network_cameras: Arc<RwLock<Vec<NetworkCameraSpec>>>,
        virtual_sources: Arc<RwLock<Vec<VirtualSourceSpec>>>,
        phone_hub: PhoneLinkHub,
        rtmp_hub: RtmpIngestHub,
    ) -> Self {
        let settings = store.load_settings().unwrap_or_default();
        let profiles = store.list_profiles().unwrap_or_default();
        let shader_watcher = UserShaderWatcher::start(store.shaders_dir()).ok();
        let (cap_tx, cap_rx) = bounded::<CaptureEvent>(64);

        let mut gpu = initial_gpu.and_then(|init| GpuProcessor::new(init).ok());
        let ui_blitter = gpu
            .as_ref()
            .filter(|g| g.is_shared_zero_copy())
            .map(GpuProcessor::create_ui_blitter);

        if let (Some(g), Some(w)) = (gpu.as_mut(), shader_watcher.as_ref()) {
            let (shader_gen, list) = w.snapshot();
            g.sync_user_shaders(shader_gen, &list);
        }

        let vcam_spec = settings.vcam.clone();
        let zebra_enabled = settings.show_zebras;
        let histogram_enabled = settings.show_histogram;
        let models_dir = ConfigStore::models_dir();
        let ai_status = scan_models_status(models_dir.clone());
        let mut auto_frame = settings.auto_frame;
        if auto_frame.enabled && ai_status.ultraface != ModelDownloadState::Ready {
            auto_frame.enabled = false;
        }
        let (ai_dl_tx, ai_dl_rx) = unbounded();
        let tools_dir = ConfigStore::tools_dir();
        let (adb_dl_tx, adb_dl_rx) = unbounded();

        let mut worker = Self {
            backend,
            store,
            persist_settings,
            ipc_socket_path,
            settings,
            profiles,
            shader_watcher,
            last_shader_gen: 0,
            gpu,
            ui_blitter,
            cpu_decoder: MjpegDecoder::new(),
            cpu_bgra_scratch: Vec::new(),
            nv12_scratch: Vec::new(),
            yuyv_scratch: Vec::new(),
            cmd_rx,
            cap_tx,
            cap_rx,
            latest_frame: Arc::new(Mutex::new(None)),
            evt_tx,
            preview,
            devices: Vec::new(),
            session: None,
            warm_device: None,
            network_cameras,
            virtual_sources,
            phone_hub,
            phone_server: None,
            last_phone_clients: 0,
            rtmp_hub,
            rtmp_server: None,
            last_rtmp_publishers: 0,
            zebra_enabled,
            histogram_enabled,
            last_histogram_at: Instant::now(),
            pending_auto_wb: false,
            models_dir,
            ai_status,
            ai_worker: None,
            auto_frame,
            auto_frame_tracker: AutoFrameTracker::new(),
            ai_dl_tx,
            ai_dl_rx,
            tools_dir,
            adb_dl_tx,
            adb_dl_rx,
            adb_installing: false,
            pending_snap: None,
            fps_measure: None,
            recorder: None,
            mic_monitor: None,
            mic_monitor_requested: false,
            vcam_spec,
            loopback_sink: None,
            pw_vcam: None,
            win_vcam: None,
            mac_vcam: None,
            last_vcam_frame_at: Instant::now(),
            stats_window_start: Instant::now(),
            captured_in_window: 0,
            output_in_window: 0,
            total_dropped: 0,
            ema_decode_ms: 0.0,
            ema_gpu_ms: 0.0,
            ema_readback_ms: 0.0,
            ema_latency_ms: 0.0,
        };

        worker.emit_effects_catalog();
        worker.emit(Event::ProfilesChanged {
            profiles: worker.profiles.clone(),
            active_profile: worker.settings.active_profile.clone(),
        });
        worker.emit(Event::AudioSourcesChanged(enumerate_audio_sources()));
        worker.emit(Event::NetworkCamerasChanged(
            worker.settings.network_cameras.clone(),
        ));
        worker.emit(Event::VirtualSourcesChanged(
            worker.settings.virtual_sources.clone(),
        ));
        worker.emit(Event::PhoneLinkStateChanged(PhoneLinkState {
            adb_available: is_adb_available_in(Some(&worker.tools_dir)),
            ..Default::default()
        }));
        worker.emit(Event::RtmpIngestStateChanged(RtmpIngestState::default()));
        worker.emit(Event::AiModelsStatusChanged(worker.ai_status.clone()));
        worker.emit(Event::AutoFrameConfigSynced(worker.auto_frame));
        worker.emit_vcam_state(None);
        worker.refresh_devices();

        if auto_open_first && !worker.devices.is_empty() {
            let preferred_id = worker
                .settings
                .last_device_id
                .clone()
                .filter(|id| worker.devices.iter().any(|d| &d.id == id))
                .unwrap_or_else(|| {
                    worker
                        .devices
                        .iter()
                        .find(|d| !d.is_loopback)
                        .unwrap_or(&worker.devices[0])
                        .id
                        .clone()
                });
            worker.open_device(preferred_id);
        }

        // Restore previously enabled virtual cameras on startup so browsers/OBS see them immediately.
        if worker.vcam_spec.enable_v4l2loopback
            || worker.vcam_spec.enable_pipewire
            || worker.vcam_spec.enable_native_vcam
        {
            let saved_vcam = worker.vcam_spec.clone();
            worker.configure_virtual_cam(saved_vcam);
        }

        worker
    }

    fn run(&mut self) {
        let hotplug_rx = self
            .backend
            .hotplug()
            .unwrap_or_else(crossbeam_channel::never);
        let ticker = crossbeam_channel::tick(Duration::from_millis(200));

        loop {
            crossbeam_channel::select! {
                recv(self.cmd_rx) -> msg => {
                    match msg {
                        Ok(Command::Shutdown) | Err(_) => break,
                        Ok(cmd) => self.handle_command(cmd),
                    }
                }
                recv(self.cap_rx) -> msg => {
                    if let Ok(ev) = msg {
                        self.handle_capture_event(ev);
                    }
                }
                recv(self.ai_dl_rx) -> msg => {
                    if let Ok((kind, res)) = msg {
                        self.handle_ai_download_finished(kind, res);
                    }
                }
                recv(self.adb_dl_rx) -> msg => {
                    if let Ok(res) = msg {
                        self.handle_adb_install_finished(res);
                    }
                }
                recv(hotplug_rx) -> _ => {
                    self.refresh_devices();
                }
                recv(ticker) -> _ => {
                    self.on_periodic_tick();
                }
            }
        }

        if let Some(mut sess) = self.session.take()
            && let Some(mut st) = sess.stream.take()
        {
            st.stop();
        }
        if let Some(rec) = self.recorder.take() {
            let path = rec.stop();
            self.emit(Event::RecordingFinished(path));
        }
        self.loopback_sink = None;
        self.pw_vcam = None;
        self.win_vcam = None;
        self.mac_vcam = None;
        if let Some(mut srv) = self.phone_server.take() {
            srv.stop();
        }
        if let Some(mut srv) = self.rtmp_server.take() {
            srv.stop();
        }
        self.ai_worker = None;
    }

    fn emit(&self, ev: Event) {
        let _ = self.evt_tx.send(ev);
    }

    fn emit_effects_catalog(&mut self) {
        let user_list = if let Some(w) = &self.shader_watcher {
            let (shader_gen, list) = w.snapshot();
            self.last_shader_gen = shader_gen;
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.sync_user_shaders(shader_gen, &list);
            }
            list
        } else {
            Vec::new()
        };
        self.emit(Event::EffectsCatalogChanged(full_effects_catalog(
            &user_list,
        )));
    }

    fn refresh_devices(&mut self) {
        match self.backend.enumerate() {
            Ok(list) => {
                self.devices = list.clone();
                self.emit(Event::DevicesChanged(list));
            }
            Err(err) => self.emit(Event::Error(format!("Failed enumerating cameras: {err}"))),
        }
    }

    fn handle_command(&mut self, cmd: Command) {
        match cmd {
            Command::RefreshDevices => self.refresh_devices(),
            Command::OpenDevice(id) => self.open_device(id),
            Command::CloseDevice => self.close_current_device(false),
            Command::SetFormat(fmt) => self.set_format(fmt),
            Command::MeasureActualFps { seconds } => {
                self.fps_measure = Some(FpsMeasurement {
                    started_at: Instant::now(),
                    target_duration: Duration::from_secs(u64::from(seconds.clamp(1, 30))),
                    frames: 0,
                });
                self.emit(Event::InfoMessage(format!(
                    "Measuring actual capture FPS over {}s…",
                    seconds.clamp(1, 30)
                )));
            }
            Command::SetControl { id, value } => self.set_control(id, value, true, true),
            Command::ResetControl { id } => {
                let default = self
                    .session
                    .as_ref()
                    .and_then(|s| s.controls.iter().find(|c| c.id == id))
                    .map(|c| c.default);
                if let Some(def) = default {
                    self.set_control(id, def, true, true);
                }
            }
            Command::ResetAllControls => self.reset_all_controls(),
            Command::SavePreset { name } => self.save_current_as_preset(name),
            Command::ApplyPreset { preset_id } => self.apply_preset(&preset_id),
            Command::DeletePreset { preset_id } => self.delete_preset(&preset_id),
            Command::SaveProfile(profile) => {
                if let Err(err) = self.store.save_profile(&profile) {
                    self.emit(Event::Error(format!("Failed saving profile: {err}")));
                } else {
                    self.profiles = self.store.list_profiles().unwrap_or_default();
                    self.emit(Event::ProfilesChanged {
                        profiles: self.profiles.clone(),
                        active_profile: self.settings.active_profile.clone(),
                    });
                }
            }
            Command::ActivateProfile(profile_id) => {
                self.settings.active_profile = profile_id.clone();
                self.save_settings_if_enabled();
                self.emit(Event::ProfilesChanged {
                    profiles: self.profiles.clone(),
                    active_profile: profile_id.clone(),
                });
                if let (Some(pid), Some(sess)) = (profile_id, self.session.as_ref()) {
                    let dev_key = sess.device.info().id.as_str().to_owned();
                    let preset_id = self
                        .profiles
                        .iter()
                        .find(|p| p.id == pid)
                        .and_then(|p| p.device_presets.get(&dev_key).cloned())
                        .or_else(|| {
                            default_preset_id_for_profile(&pid)
                                .filter(|id| sess.config.presets.contains_key(*id))
                                .map(str::to_owned)
                        });
                    if let Some(preset_id) = preset_id {
                        self.apply_preset(&preset_id);
                    }
                }
            }
            Command::DeleteProfile(profile_id) => {
                let _ = self.store.delete_profile(&profile_id);
                if self.settings.active_profile.as_deref() == Some(profile_id.as_str()) {
                    self.settings.active_profile = None;
                    self.save_settings_if_enabled();
                }
                self.profiles = self.store.list_profiles().unwrap_or_default();
                self.emit(Event::ProfilesChanged {
                    profiles: self.profiles.clone(),
                    active_profile: self.settings.active_profile.clone(),
                });
            }
            Command::SetEffects(chain) => {
                if let Some(sess) = self.session.as_mut() {
                    sess.config.last_effects = chain.clone();
                    let _ = self.store.save_device(&sess.config);
                    self.emit(Event::EffectsChainChanged(chain));
                }
                self.sync_ai_worker();
            }
            Command::ReloadShaders => {
                if let Some(w) = &self.shader_watcher {
                    w.reload_now();
                }
                self.emit_effects_catalog();
            }
            Command::TakeSnapshot(spec) => {
                self.settings.snapshot = spec.clone();
                self.save_settings_if_enabled();
                let delay = spec.delay_secs;
                let burst = spec.burst_count.clamp(1, 20);
                if delay > 0 {
                    self.emit(Event::SnapshotCountdown(delay));
                }
                self.pending_snap = Some(PendingSnapshots {
                    spec,
                    remaining_burst: burst,
                    trigger_at: Instant::now() + Duration::from_secs(u64::from(delay)),
                    last_announced_sec: delay,
                });
            }
            Command::StartRecording(spec) => self.start_recording(spec),
            Command::PauseRecording(paused) => {
                let st = self.recorder.as_mut().map(|rec| {
                    rec.set_paused(paused);
                    rec.state()
                });
                if let Some(st) = st {
                    self.emit(Event::RecordingStateChanged(st));
                }
            }
            Command::StopRecording => {
                if let Some(rec) = self.recorder.take() {
                    let evt_tx = self.evt_tx.clone();
                    self.emit(Event::RecordingStateChanged(RecordingState::Idle));
                    let _ = thread::Builder::new()
                        .name("lecam-rec-finalize".to_owned())
                        .spawn(move || {
                            let written = rec.frames_written();
                            let path = rec.stop();
                            if written == 0 {
                                let _ = std::fs::remove_file(&path);
                                let _ = evt_tx.send(Event::Error(
                                    "Recording stopped with 0 video frames captured — ensure the camera stream is active.".to_owned(),
                                ));
                            } else {
                                let _ = evt_tx.send(Event::RecordingFinished(path));
                            }
                        });
                    self.sync_mic_monitor(false);
                }
            }
            Command::SetVirtualCam(spec) => self.configure_virtual_cam(spec),
            Command::RefreshLoopbackDevices => self.emit_vcam_state(None),
            Command::UpdateRecordSpec(spec) => {
                let prev_dev = self.settings.record.audio_device.clone();
                self.settings.record = spec;
                self.save_settings_if_enabled();
                self.sync_mic_monitor(prev_dev != self.settings.record.audio_device);
            }
            Command::SetMicMonitorActive(active) => {
                self.mic_monitor_requested = active;
                self.sync_mic_monitor(false);
            }
            Command::AddNetworkCamera { name, url } => self.add_network_camera(name, url),
            Command::RemoveNetworkCamera { id } => self.remove_network_camera(&id),
            Command::StartPhoneLink => self.start_phone_link(),
            Command::StopPhoneLink => self.stop_phone_link(),
            Command::SetPhoneLinkUsbReverse(enable) => self.set_phone_link_usb_reverse(enable),
            Command::InstallAdb => self.start_adb_install(),
            Command::StartRtmpIngest => self.start_rtmp_ingest(),
            Command::StopRtmpIngest => self.stop_rtmp_ingest(),
            Command::AddVirtualSource { name, kind } => self.add_virtual_source(name, kind),
            Command::RemoveVirtualSource { id } => self.remove_virtual_source(&id),
            Command::OpenScreenCast => self.open_device(DeviceId::new(SCREEN_CAST_DEVICE_ID)),
            Command::SetZebraEnabled(on) => {
                self.zebra_enabled = on;
                self.settings.show_zebras = on;
                self.save_settings_if_enabled();
            }
            Command::SetHistogramEnabled(on) => {
                self.histogram_enabled = on;
                self.settings.show_histogram = on;
                self.save_settings_if_enabled();
            }
            Command::AutoWhiteBalance => {
                self.pending_auto_wb = true;
            }
            Command::GeneratePresetSwatches => self.generate_preset_swatches(),
            Command::SetAutoFrame(cfg) => {
                let mut next = cfg;
                if next.enabled && self.ai_status.ultraface != ModelDownloadState::Ready {
                    next.enabled = false;
                    self.emit(Event::Error(
                        "Download the UltraFace Face Tracker model (1.3 MB) first to enable Smart Auto-Framing."
                            .to_owned(),
                    ));
                }
                self.auto_frame = next;
                self.settings.auto_frame = next;
                self.save_settings_if_enabled();
                if !next.enabled {
                    self.auto_frame_tracker.reset();
                }
                self.emit(Event::AutoFrameConfigSynced(next));
                self.sync_ai_worker();
            }
            Command::DownloadAiModel(kind) => self.start_ai_model_download(kind),
            Command::DeleteAiModel(kind) => match delete_cached_model(&self.models_dir, kind) {
                Ok(()) => {
                    match kind {
                        AiModelKind::SelfieSegmentation => {
                            self.ai_status.selfie_seg = ModelDownloadState::NotDownloaded;
                        }
                        AiModelKind::UltraFace320 => {
                            self.ai_status.ultraface = ModelDownloadState::NotDownloaded;
                            if self.auto_frame.enabled {
                                self.auto_frame.enabled = false;
                                self.settings.auto_frame.enabled = false;
                                self.save_settings_if_enabled();
                                self.emit(Event::AutoFrameConfigSynced(self.auto_frame));
                            }
                        }
                    }
                    self.sync_ai_worker();
                    self.emit(Event::AiModelsStatusChanged(self.ai_status.clone()));
                    self.emit(Event::InfoMessage(format!(
                        "Removed cached {} model",
                        model_spec(kind).display_name
                    )));
                }
                Err(err) => {
                    self.emit(Event::Error(format!("Failed deleting AI model: {err}")));
                }
            },
            Command::RefreshAiModels => {
                let fresh = scan_models_status(self.models_dir.clone());
                if self.ai_status.selfie_seg != ModelDownloadState::Downloading {
                    self.ai_status.selfie_seg = fresh.selfie_seg;
                }
                if self.ai_status.ultraface != ModelDownloadState::Downloading {
                    self.ai_status.ultraface = fresh.ultraface;
                }
                self.sync_ai_worker();
                self.emit(Event::AiModelsStatusChanged(self.ai_status.clone()));
            }
            Command::IpcRequest { req, reply_tx } => {
                let resp = self.handle_ipc_request(req);
                let _ = reply_tx.send(resp);
            }
            Command::GpuReset(init) => match GpuProcessor::new(init) {
                Ok(mut proc) => {
                    if let Some(w) = &self.shader_watcher {
                        let (shader_gen, list) = w.snapshot();
                        proc.sync_user_shaders(shader_gen, &list);
                    }
                    self.ui_blitter = if proc.is_shared_zero_copy() {
                        Some(proc.create_ui_blitter())
                    } else {
                        None
                    };
                    self.gpu = Some(proc);
                }
                Err(err) => {
                    self.gpu = None;
                    self.ui_blitter = None;
                    self.emit(Event::Error(format!(
                        "GPU pipeline unavailable, falling back to CPU preview: {err}"
                    )));
                }
            },
            Command::Shutdown => {}
        }
    }

    fn save_settings_if_enabled(&self) {
        if !self.persist_settings {
            return;
        }
        // Merge only engine-owned fields onto the latest on-disk settings so UI preferences
        // (theme, keybindings, font scale, sidebar width/side, window bounds) are never clobbered.
        let mut merged = self
            .store
            .load_settings()
            .unwrap_or_else(|_| self.settings.clone());
        merged.last_device_id = self.settings.last_device_id.clone();
        merged.active_profile = self.settings.active_profile.clone();
        merged.show_zebras = self.settings.show_zebras;
        merged.show_histogram = self.settings.show_histogram;
        merged.snapshot = self.settings.snapshot.clone();
        merged.record = self.settings.record.clone();
        merged.vcam = self.settings.vcam.clone();
        merged.network_cameras = self.settings.network_cameras.clone();
        merged.virtual_sources = self.settings.virtual_sources.clone();
        merged.auto_frame = self.settings.auto_frame;
        let _ = self.store.save_settings(&merged);
    }

    fn add_network_camera(&mut self, name: String, url: String) {
        let trimmed_url = url.trim().to_owned();
        if let Err(err) = validate_network_stream_url(&trimmed_url) {
            self.emit(Event::Error(err));
            return;
        }
        let clean_name = if name.trim().is_empty() {
            format!("Network Cam {}", self.settings.network_cameras.len() + 1)
        } else {
            name.trim().to_owned()
        };
        let base_slug = {
            let s = slugify_control_name(&clean_name);
            if s.is_empty() { "stream".to_owned() } else { s }
        };
        let mut id = base_slug.clone();
        let mut n = 2usize;
        while self.settings.network_cameras.iter().any(|c| c.id == id) {
            id = format!("{base_slug}_{n}");
            n += 1;
        }

        let spec = NetworkCameraSpec {
            id,
            name: clean_name,
            url: trimmed_url,
        };
        let dev_id = spec.device_id();
        self.settings.network_cameras.push(spec);
        *self.network_cameras.write() = self.settings.network_cameras.clone();
        self.save_settings_if_enabled();
        self.emit(Event::NetworkCamerasChanged(
            self.settings.network_cameras.clone(),
        ));
        self.refresh_devices();
        self.open_device(dev_id);
    }

    fn remove_network_camera(&mut self, id: &str) {
        let target_dev_id = DeviceId::new(format!("net-{id}"));
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.device.info().id == target_dev_id)
        {
            self.close_current_device(false);
        }
        self.settings.network_cameras.retain(|c| c.id != id);
        *self.network_cameras.write() = self.settings.network_cameras.clone();
        self.save_settings_if_enabled();
        self.emit(Event::NetworkCamerasChanged(
            self.settings.network_cameras.clone(),
        ));
        self.refresh_devices();
    }

    fn start_phone_link(&mut self) {
        if let Some(srv) = self.phone_server.as_mut() {
            srv.refresh_adb_availability();
            let st = srv.state(None);
            self.emit(Event::PhoneLinkStateChanged(st));
            return;
        }
        match PhoneLinkServer::start(
            self.phone_hub.clone(),
            &ConfigStore::tls_dir(),
            &self.tools_dir,
        ) {
            Ok(srv) => {
                let st = srv.state(None);
                self.last_phone_clients = st.connected_clients;
                self.phone_server = Some(srv);
                self.emit(Event::PhoneLinkStateChanged(st));
            }
            Err(err) => {
                self.emit(Event::PhoneLinkStateChanged(PhoneLinkState {
                    adb_available: is_adb_available_in(Some(&self.tools_dir)),
                    last_error: Some(err.to_string()),
                    ..Default::default()
                }));
                self.emit(Event::Error(format!("Failed starting Phone Link: {err}")));
            }
        }
    }

    fn stop_phone_link(&mut self) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.device.info().id.as_str() == PHONE_LINK_DEVICE_ID)
        {
            self.close_current_device(false);
        }
        if let Some(mut srv) = self.phone_server.take() {
            srv.stop();
        }
        self.last_phone_clients = 0;
        self.emit(Event::PhoneLinkStateChanged(PhoneLinkState {
            adb_available: is_adb_available_in(Some(&self.tools_dir)),
            ..Default::default()
        }));
        self.refresh_devices();
    }

    fn start_adb_install(&mut self) {
        if self.adb_installing {
            return;
        }
        self.adb_installing = true;
        self.emit(Event::InfoMessage(
            "Downloading Android Platform-Tools (ADB, ~6 MB)…".to_owned(),
        ));
        let dir = self.tools_dir.clone();
        let tx = self.adb_dl_tx.clone();
        let _ = thread::Builder::new()
            .name("lecam-adb-install".to_owned())
            .spawn(move || {
                let res = install_adb_platform_tools(&dir).map_err(|e| e.to_string());
                let _ = tx.send(res);
            });
    }

    fn handle_adb_install_finished(&mut self, res: std::result::Result<PathBuf, String>) {
        self.adb_installing = false;
        match res {
            Ok(_bin) => {
                let st = if let Some(srv) = self.phone_server.as_mut() {
                    srv.refresh_adb_availability();
                    srv.state(None)
                } else {
                    PhoneLinkState {
                        adb_available: is_adb_available_in(Some(&self.tools_dir)),
                        ..Default::default()
                    }
                };
                self.emit(Event::PhoneLinkStateChanged(st));
                self.emit(Event::InfoMessage(
                    "Android Platform-Tools (ADB) installed! You can now toggle Android USB mode."
                        .to_owned(),
                ));
            }
            Err(err) => {
                let st = self.phone_server.as_mut().map(|srv| {
                    srv.refresh_adb_availability();
                    srv.state(Some(err.clone()))
                });
                if let Some(st) = st {
                    self.emit(Event::PhoneLinkStateChanged(st));
                }
                self.emit(Event::Error(err));
            }
        }
    }

    fn set_phone_link_usb_reverse(&mut self, enable: bool) {
        if enable && self.phone_server.is_none() {
            self.start_phone_link();
        }
        let outcome = if let Some(srv) = self.phone_server.as_mut() {
            match srv.set_usb_reverse(enable) {
                Ok(()) => Some((srv.state(None), None)),
                Err(err) => {
                    let msg = err.to_string();
                    Some((srv.state(Some(msg.clone())), Some(msg)))
                }
            }
        } else {
            None
        };
        if let Some((st, err_opt)) = outcome {
            self.emit(Event::PhoneLinkStateChanged(st));
            if let Some(msg) = err_opt {
                self.emit(Event::Error(msg));
            }
        }
    }

    fn start_rtmp_ingest(&mut self) {
        if let Some(srv) = &self.rtmp_server {
            self.emit(Event::RtmpIngestStateChanged(srv.state(None)));
            return;
        }
        match RtmpIngestServer::start(self.rtmp_hub.clone()) {
            Ok(srv) => {
                let st = srv.state(None);
                self.last_rtmp_publishers = st.connected_publishers;
                self.rtmp_server = Some(srv);
                self.emit(Event::RtmpIngestStateChanged(st));
            }
            Err(err) => {
                let msg = err.to_string();
                self.emit(Event::RtmpIngestStateChanged(RtmpIngestState {
                    last_error: Some(msg.clone()),
                    ..Default::default()
                }));
                self.emit(Event::Error(format!("Failed starting RTMP ingest: {msg}")));
            }
        }
    }

    fn stop_rtmp_ingest(&mut self) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.device.info().id.as_str() == RTMP_INGEST_DEVICE_ID)
        {
            self.close_current_device(false);
        }
        if let Some(mut srv) = self.rtmp_server.take() {
            srv.stop();
        }
        self.last_rtmp_publishers = 0;
        self.emit(Event::RtmpIngestStateChanged(RtmpIngestState::default()));
        self.refresh_devices();
    }

    fn add_virtual_source(&mut self, name: String, kind: VirtualSourceKind) {
        let clean_name = if name.trim().is_empty() {
            match &kind {
                VirtualSourceKind::ImageFile { path } => path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Image Source")
                    .to_owned(),
                VirtualSourceKind::VideoFile { path, .. } => path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Video Source")
                    .to_owned(),
                VirtualSourceKind::ScreenCast => "Screen / Window Share".to_owned(),
            }
        } else {
            name.trim().to_owned()
        };
        let base_slug = {
            let s = slugify_control_name(&clean_name);
            let capped: String = s.chars().take(32).collect();
            if capped.is_empty() {
                "vsrc".to_owned()
            } else {
                capped
            }
        };
        let mut id = base_slug.clone();
        let mut n = 2usize;
        while self.settings.virtual_sources.iter().any(|v| v.id == id) {
            id = format!("{base_slug}_{n}");
            n += 1;
        }
        let spec = VirtualSourceSpec {
            id,
            name: clean_name,
            kind,
        };
        let dev_id = spec.device_id();
        self.settings.virtual_sources.push(spec);
        *self.virtual_sources.write() = self.settings.virtual_sources.clone();
        self.save_settings_if_enabled();
        self.emit(Event::VirtualSourcesChanged(
            self.settings.virtual_sources.clone(),
        ));
        self.refresh_devices();
        self.open_device(dev_id);
    }

    fn remove_virtual_source(&mut self, id: &str) {
        let target_dev_id = DeviceId::new(format!("vsrc-{id}"));
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.device.info().id == target_dev_id)
        {
            self.close_current_device(false);
        }
        self.settings.virtual_sources.retain(|v| v.id != id);
        *self.virtual_sources.write() = self.settings.virtual_sources.clone();
        self.save_settings_if_enabled();
        self.emit(Event::VirtualSourcesChanged(
            self.settings.virtual_sources.clone(),
        ));
        self.refresh_devices();
    }

    fn apply_auto_white_balance(&mut self, bgra: &[u8]) {
        let Some((temp, tint)) = compute_gray_world_wb_bgra(bgra) else {
            self.emit(Event::Error(
                "Auto WB needs a midtone scene (avoid pure black or clipped white).".to_owned(),
            ));
            return;
        };
        let updated_chain = if let Some(sess) = self.session.as_mut() {
            if let Some(node) = sess
                .config
                .last_effects
                .nodes
                .iter_mut()
                .find(|n| n.effect_id == "color_grade")
            {
                node.enabled = true;
                node.params
                    .insert("temperature".to_owned(), ParamValue::Float(temp));
                node.params
                    .insert("tint".to_owned(), ParamValue::Float(tint));
            } else if let Some(meta) = builtin_effects_catalog()
                .into_iter()
                .find(|m| m.id == "color_grade")
            {
                let next_id = sess
                    .config
                    .last_effects
                    .nodes
                    .iter()
                    .map(|n| n.instance_id)
                    .max()
                    .unwrap_or(100)
                    + 1;
                let mut node = EffectNodeSpec::new(next_id, &meta);
                node.params
                    .insert("temperature".to_owned(), ParamValue::Float(temp));
                node.params
                    .insert("tint".to_owned(), ParamValue::Float(tint));
                sess.config.last_effects.nodes.insert(0, node);
            }
            let _ = self.store.save_device(&sess.config);
            Some(sess.config.last_effects.clone())
        } else {
            None
        };
        if let Some(chain) = updated_chain {
            self.emit(Event::EffectsChainChanged(chain));
            self.emit(Event::InfoMessage(format!(
                "Auto WB applied (temp {temp:+.2}, tint {tint:+.2})"
            )));
        }
    }

    fn generate_preset_swatches(&mut self) {
        let Some(sess) = self.session.as_ref() else {
            return;
        };
        let presets: Vec<(String, EffectChainSpec)> = sess
            .config
            .presets
            .values()
            .map(|p| (p.id.clone(), p.effects.clone()))
            .collect();
        if presets.is_empty() {
            return;
        }
        let sw_controls = sess.sw_controls;
        let base_frame = self
            .latest_frame
            .lock()
            .clone()
            .unwrap_or_else(|| make_studio_reference_frame(160, 90));

        let mut swatches: Vec<(String, Vec<u8>)> = Vec::with_capacity(presets.len());
        if let Some(gpu) = self.gpu.as_mut() {
            for (id, fx) in presets {
                if let Ok(png) =
                    gpu.render_preset_swatch_png(&base_frame, &fx, sw_controls, 128, 72)
                {
                    swatches.push((id, png));
                }
            }
        } else {
            let mut bgra = Vec::new();
            if let Ok((w, h)) = cpu_frame_to_bgra(&mut self.cpu_decoder, &base_frame, &mut bgra)
                && let Ok(png) = encode_bgra_png(&bgra, w, h)
            {
                for (id, _) in presets {
                    swatches.push((id, png.clone()));
                }
            }
        }
        if !swatches.is_empty() {
            self.emit(Event::PresetSwatchesReady(swatches));
        }
    }

    /// Starts or stops the live microphone level monitor strictly on demand so LeCam never
    /// holds the microphone open while idle or during calls in browsers/OBS.
    fn sync_mic_monitor(&mut self, device_changed: bool) {
        let should_run = self.recorder.is_none()
            && self.mic_monitor_requested
            && self.settings.record.include_audio;
        if !should_run {
            self.mic_monitor = None;
            return;
        }
        let filter = MicNoiseFilter::from(&self.settings.record);
        if device_changed || self.mic_monitor.is_none() {
            self.mic_monitor =
                MicLevelMonitor::start(self.settings.record.audio_device.clone(), filter);
        } else if let Some(mon) = &self.mic_monitor {
            mon.update_filter(filter);
        }
    }

    fn close_current_device(&mut self, keep_warm: bool) {
        if !keep_warm {
            self.warm_device = None;
        }
        if let Some(mut sess) = self.session.take() {
            if let Some(mut st) = sess.stream.take() {
                st.stop();
            }
            let _ = self.store.save_device(&sess.config);
            if keep_warm {
                self.warm_device = Some(WarmDevice {
                    id: sess.device.info().id.clone(),
                    device: sess.device,
                    parked_at: Instant::now(),
                });
            }
            self.emit(Event::Closed);
            self.sync_ai_worker();
        }
    }

    fn open_device(&mut self, id: DeviceId) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.device.info().id == id)
        {
            return;
        }
        self.close_current_device(true);

        let device_res = if let Some(warm) = self.warm_device.take() {
            if warm.id == id {
                Ok(warm.device)
            } else {
                self.backend.open(&id)
            }
        } else {
            self.backend.open(&id)
        };

        let mut device = match device_res {
            Ok(d) => d,
            Err(err) => {
                self.emit(Event::Error(format!("Failed opening {id}: {err}")));
                return;
            }
        };

        let info = device.info().clone();
        let formats = match device.formats() {
            Ok(f) => f,
            Err(err) => {
                self.emit(Event::Error(format!(
                    "Failed querying formats on {}: {err}",
                    info.name
                )));
                return;
            }
        };
        let mut controls = device.controls().unwrap_or_default();
        let sw_fallbacks = ControlDesc::synthesize_software_fallbacks(&controls);
        controls.extend(sw_fallbacks);

        let mut cfg = self
            .store
            .load_device(&info.id, &info.name)
            .unwrap_or_else(|_| DeviceConfig::new(info.id.clone(), info.name.clone()));

        // Check if active profile specifies an auto-apply preset for this camera
        let profile_preset = self
            .settings
            .active_profile
            .as_ref()
            .and_then(|pid| self.profiles.iter().find(|p| &p.id == pid))
            .filter(|p| p.auto_apply_on_connect)
            .and_then(|p| {
                p.device_presets
                    .get(info.id.as_str())
                    .map(String::as_str)
                    .or_else(|| default_preset_id_for_profile(&p.id))
            })
            .and_then(|preset_id| cfg.presets.get(preset_id))
            .cloned();

        if let Some(preset) = &profile_preset {
            if let Some(f) = preset.format {
                cfg.last_format = Some(f);
            }
            cfg.last_controls = preset.controls.clone();
            cfg.last_effects = preset.effects.clone();
            cfg.active_preset = Some(preset.id.clone());
        }

        let target_format = cfg
            .last_format
            .or_else(|| choose_preferred_format(&formats))
            .unwrap_or_else(|| FrameFormat::new(lecam_core::PixelFormat::Mjpeg, 640, 480, 30));

        let mut sw_controls = SoftwareControls::default();
        // Apply remembered/preset controls in safe auto-before-manual dependency order
        let ordered_entries: Vec<(String, i64)> = cfg
            .last_controls
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        for (slug, val) in sort_preset_controls(&ordered_entries) {
            if let Some(c) = controls.iter_mut().find(|c| c.slug == slug) {
                if c.is_software {
                    apply_sw_control(&mut sw_controls, c.id, val);
                    c.value = val;
                } else if let Ok(clamped) = device.set_control(c.id, val) {
                    c.value = clamped;
                    cfg.last_controls.insert(slug, clamped);
                }
            }
        }

        // Refresh hardware control flags after batch apply (in case auto modes changed INACTIVE flags)
        if let Ok(fresh_hw) = device.controls() {
            for hw in fresh_hw {
                if let Some(existing) = controls.iter_mut().find(|c| c.id == hw.id) {
                    existing.value = hw.value;
                    existing.flags = hw.flags;
                }
            }
        }

        let stream = match self.start_device_stream(&mut *device, &target_format) {
            Ok(s) => s,
            Err(err) => {
                self.emit(Event::Error(format!(
                    "Failed starting video stream on {}: {err}",
                    info.name
                )));
                return;
            }
        };
        let active_format = stream.negotiated_format();
        cfg.last_format = Some(active_format);
        let _ = self.store.save_device(&cfg);

        self.settings.last_device_id = Some(info.id.clone());
        self.save_settings_if_enabled();

        let presets: Vec<DevicePreset> = cfg.presets.values().cloned().collect();
        let active_preset = cfg.active_preset.clone();
        let effects = cfg.last_effects.clone();

        self.emit(Event::Opened(Box::new(OpenedEvent {
            device: info,
            active_format,
            formats: formats.clone(),
            controls: controls.clone(),
            presets,
            active_preset,
            effects,
        })));

        self.session = Some(ActiveSession {
            device,
            stream: Some(stream),
            active_format,
            _formats: formats,
            controls,
            sw_controls,
            config: cfg,
        });
        self.sync_ai_worker();
    }

    fn start_device_stream(
        &self,
        device: &mut dyn CaptureDevice,
        fmt: &FrameFormat,
    ) -> Result<StreamHandle> {
        let tx = self.cap_tx.clone();
        let latest = Arc::clone(&self.latest_frame);
        device.start(
            fmt,
            Box::new(move |ev| match ev {
                CaptureEvent::Frame(frame) => {
                    // Always store latest frame and wake processing channel without blocking capture
                    *latest.lock() = Some(frame.clone());
                    let _ = tx.try_send(CaptureEvent::Frame(frame));
                }
                other => {
                    let _ = tx.try_send(other);
                }
            }),
        )
    }

    fn set_format(&mut self, requested: FrameFormat) {
        let Some(mut sess) = self.session.take() else {
            return;
        };
        if let Some(mut old_stream) = sess.stream.take() {
            old_stream.stop();
        }
        match self.start_device_stream(&mut *sess.device, &requested) {
            Ok(new_stream) => {
                let negotiated = new_stream.negotiated_format();
                sess.active_format = negotiated;
                sess.config.last_format = Some(negotiated);
                sess.stream = Some(new_stream);
                let _ = self.store.save_device(&sess.config);
                self.emit(Event::FormatChanged(negotiated));
            }
            Err(err) => {
                self.emit(Event::Error(format!(
                    "Failed switching format to {requested}: {err}"
                )));
                // Attempt fallback to previous format
                let prev = sess.active_format;
                if let Ok(restored) = self.start_device_stream(&mut *sess.device, &prev) {
                    sess.stream = Some(restored);
                }
            }
        }
        self.session = Some(sess);
    }

    fn set_control(&mut self, id: u32, value: i64, persist: bool, emit_error: bool) {
        let mut events_to_emit = Vec::new();
        if let Some(sess) = self.session.as_mut() {
            if is_software_control_id(id) {
                let clamped = apply_sw_control(&mut sess.sw_controls, id, value);
                if let Some(desc) = sess.controls.iter_mut().find(|c| c.id == id) {
                    desc.value = clamped;
                    if persist {
                        sess.config.last_controls.insert(desc.slug.clone(), clamped);
                        let _ = self.store.save_device(&sess.config);
                    }
                    events_to_emit.push(Event::ControlChanged {
                        id,
                        value: clamped,
                        flags: desc.flags,
                    });
                }
            } else {
                // During bulk operations (Reset all / Apply preset), skip controls that are
                // currently auto-locked/inactive or already at the requested value so V4L2/UVC
                // drivers never emit spurious errors (e.g. White Balance Temp while Auto WB is on).
                if !emit_error
                    && let Some(desc) = sess.controls.iter().find(|c| c.id == id)
                    && (!desc.flags.is_writable() || desc.value == value)
                {
                    return;
                }
                match sess.device.set_control(id, value) {
                    Ok(clamped) => {
                        let mut changed_auto = false;
                        if let Some(desc) = sess.controls.iter_mut().find(|c| c.id == id) {
                            desc.value = clamped;
                            changed_auto = lecam_core::is_auto_mode_slug(&desc.slug);
                            if persist {
                                sess.config.last_controls.insert(desc.slug.clone(), clamped);
                                let _ = self.store.save_device(&sess.config);
                            }
                            events_to_emit.push(Event::ControlChanged {
                                id,
                                value: clamped,
                                flags: desc.flags,
                            });
                        }
                        if changed_auto && let Ok(fresh) = sess.device.controls() {
                            for hw in fresh {
                                if let Some(existing) =
                                    sess.controls.iter_mut().find(|c| c.id == hw.id)
                                    && (existing.flags != hw.flags || existing.value != hw.value)
                                {
                                    existing.flags = hw.flags;
                                    existing.value = hw.value;
                                    events_to_emit.push(Event::ControlChanged {
                                        id: hw.id,
                                        value: hw.value,
                                        flags: hw.flags,
                                    });
                                }
                            }
                        }
                    }
                    Err(err) => {
                        if emit_error {
                            events_to_emit.push(Event::Error(format!(
                                "Failed setting control 0x{id:08x}: {err}"
                            )));
                        } else {
                            tracing::debug!(
                                "Skipping locked/rejected hardware control 0x{id:08x} = {value} during bulk update: {err}"
                            );
                        }
                    }
                }
            }
        }
        for ev in events_to_emit {
            self.emit(ev);
        }
    }

    fn reset_all_controls(&mut self) {
        let Some(sess) = self.session.as_ref() else {
            return;
        };
        let defaults: Vec<(String, (u32, i64))> = sess
            .controls
            .iter()
            .filter(|c| !matches!(c.kind, lecam_core::ControlKind::Button))
            .map(|c| (c.slug.clone(), (c.id, c.default)))
            .collect();
        for (_, (id, def)) in sort_preset_controls(&defaults) {
            self.set_control(id, def, false, false);
        }
        let mut sync_events = Vec::new();
        if let Some(sess) = self.session.as_mut() {
            if let Ok(fresh) = sess.device.controls() {
                for hw in fresh {
                    if let Some(existing) = sess.controls.iter_mut().find(|c| c.id == hw.id)
                        && (existing.flags != hw.flags || existing.value != hw.value)
                    {
                        existing.flags = hw.flags;
                        existing.value = hw.value;
                        sync_events.push(Event::ControlChanged {
                            id: hw.id,
                            value: hw.value,
                            flags: hw.flags,
                        });
                    }
                }
            }
            sess.config.last_controls.clear();
            for c in &sess.controls {
                sess.config.last_controls.insert(c.slug.clone(), c.value);
            }
            let _ = self.store.save_device(&sess.config);
        }
        for ev in sync_events {
            self.emit(ev);
        }
    }

    fn save_current_as_preset(&mut self, name: String) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut preset = DevicePreset::new(trimmed);
        let mut emit_payload = None;
        if let Some(sess) = self.session.as_mut() {
            preset.format = Some(sess.active_format);
            let mut ctrls = BTreeMap::new();
            for c in &sess.controls {
                if !matches!(c.kind, lecam_core::ControlKind::Button) {
                    ctrls.insert(c.slug.clone(), c.value);
                }
            }
            preset.controls = ctrls;
            preset.effects = sess.config.last_effects.clone();
            preset.vcam = Some(self.vcam_spec.clone());
            preset.record = Some(self.settings.record.clone());

            sess.config
                .presets
                .insert(preset.id.clone(), preset.clone());
            sess.config.active_preset = Some(preset.id.clone());
            let _ = self.store.save_device(&sess.config);
            emit_payload = Some((
                sess.config.presets.values().cloned().collect(),
                sess.config.active_preset.clone(),
            ));
        }
        if let Some((presets, active_preset)) = emit_payload {
            self.emit(Event::PresetsChanged {
                presets,
                active_preset,
            });
        }
    }

    fn apply_preset(&mut self, preset_id: &str) {
        let Some(preset) = self
            .session
            .as_ref()
            .and_then(|s| s.config.presets.get(preset_id))
            .cloned()
        else {
            return;
        };

        if let Some(fmt) = preset.format
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.active_format != fmt)
        {
            self.set_format(fmt);
        }

        let entries: Vec<(String, i64)> = preset
            .controls
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        for (slug, val) in sort_preset_controls(&entries) {
            let id = self
                .session
                .as_ref()
                .and_then(|s| s.controls.iter().find(|c| c.slug == slug))
                .map(|c| c.id);
            if let Some(ctrl_id) = id {
                self.set_control(ctrl_id, val, false, false);
            }
        }

        let mut presets_payload = None;
        if let Some(sess) = self.session.as_mut() {
            sess.config.last_effects = preset.effects.clone();
            sess.config.active_preset = Some(preset.id.clone());
            sess.config.last_controls = preset.controls.clone();
            let _ = self.store.save_device(&sess.config);
            presets_payload = Some((
                sess.config.presets.values().cloned().collect(),
                sess.config.active_preset.clone(),
            ));
        }
        self.emit(Event::EffectsChainChanged(preset.effects));
        self.sync_ai_worker();
        if let Some((presets, active_preset)) = presets_payload {
            self.emit(Event::PresetsChanged {
                presets,
                active_preset,
            });
        }
    }

    fn delete_preset(&mut self, preset_id: &str) {
        let mut payload = None;
        if let Some(sess) = self.session.as_mut() {
            sess.config.presets.remove(preset_id);
            if sess.config.active_preset.as_deref() == Some(preset_id) {
                sess.config.active_preset = None;
            }
            let _ = self.store.save_device(&sess.config);
            payload = Some((
                sess.config.presets.values().cloned().collect(),
                sess.config.active_preset.clone(),
            ));
        }
        if let Some((presets, active_preset)) = payload {
            self.emit(Event::PresetsChanged {
                presets,
                active_preset,
            });
        }
    }

    fn start_recording(&mut self, spec: RecordSpec) {
        if let Some(existing) = self.recorder.take() {
            let path = existing.stop();
            self.emit(Event::RecordingFinished(path));
        }
        let Some(sess) = self.session.as_ref() else {
            self.emit(Event::Error(
                "Cannot start recording without an active camera".to_owned(),
            ));
            return;
        };
        self.settings.record = spec.clone();
        self.save_settings_if_enabled();

        let out_dir = spec
            .output_dir
            .clone()
            .unwrap_or_else(ConfigStore::default_videos_dir);
        let width = sess.active_format.width;
        let height = sess.active_format.height;
        let fps = sess.active_format.interval.fps_rounded().max(1);

        // Release standalone mic monitor during recording so the recorder has sole mic capture
        // and drives the live dBFS meter directly from its own `level` element.
        self.mic_monitor = None;

        match GstRecorder::start(&spec, width, height, fps, &out_dir) {
            Ok(rec) => {
                if let Some(notice) = rec.fallback_notice() {
                    self.emit(Event::InfoMessage(notice.to_owned()));
                }
                self.emit(Event::RecordingStateChanged(rec.state()));
                self.recorder = Some(rec);
            }
            Err(err) => {
                self.sync_mic_monitor(false);
                let msg = format!("Recorder failed to start: {err}");
                self.emit(Event::RecordingStateChanged(RecordingState::Error(
                    msg.clone(),
                )));
                self.emit(Event::Error(msg));
            }
        }
    }

    fn configure_virtual_cam(&mut self, spec: VcamSpec) {
        self.vcam_spec = spec.clone();
        self.settings.vcam = spec.clone();
        self.save_settings_if_enabled();

        let (cam_w, cam_h, cam_fps) = self.session.as_ref().map_or((1280, 720, 30), |s| {
            (
                s.active_format.width,
                s.active_format.height,
                s.active_format.interval.fps_rounded().max(1),
            )
        });
        let out_w = spec.output_width.unwrap_or(cam_w);
        let out_h = spec.output_height.unwrap_or(cam_h);
        let out_fps = spec.output_fps.unwrap_or(cam_fps);

        let mut last_err: Option<String> = None;

        // 1. v4l2loopback sink
        if spec.enable_v4l2loopback {
            let loopbacks = discover_v4l2loopback_devices();
            let chosen_path = spec
                .loopback_device
                .clone()
                .filter(|p| loopbacks.iter().any(|d| &d.path == p))
                .or_else(|| loopbacks.first().map(|d| d.path.clone()));
            if let Some(path) = chosen_path {
                let needs_reopen = self
                    .loopback_sink
                    .as_ref()
                    .is_none_or(|s| s.device_path() != path);
                let paused_img = spec
                    .paused_image_path
                    .as_deref()
                    .filter(|p| !p.as_os_str().is_empty());
                if needs_reopen {
                    match V4l2LoopbackSink::open(&path, out_w, out_h, out_fps, paused_img) {
                        Ok(sink) => {
                            self.last_vcam_frame_at = Instant::now();
                            self.loopback_sink = Some(sink);
                        }
                        Err(err) => {
                            last_err = Some(err.to_string());
                            self.loopback_sink = None;
                        }
                    }
                } else if let Some(sink) = self.loopback_sink.as_mut() {
                    sink.set_paused_image(paused_img);
                }
            } else {
                self.loopback_sink = None;
                let chk = check_v4l2loopback_module();
                if !chk.installed {
                    last_err = Some(format!(
                        "v4l2loopback is not installed for kernel {}. Install `{}` or use PipeWire Camera above for OBS.",
                        chk.kernel_release, chk.install_hint_cmd
                    ));
                } else {
                    last_err = Some(
                        "v4l2loopback is not loaded yet. Click 'Load module' below to create /dev/video10."
                            .to_owned(),
                    );
                }
            }
        } else {
            self.loopback_sink = None;
        }

        // 2. PipeWire virtual camera node
        if spec.enable_pipewire {
            let paused_img = spec
                .paused_image_path
                .as_deref()
                .filter(|p| !p.as_os_str().is_empty());
            let needs_restart = self
                .pw_vcam
                .as_ref()
                .is_none_or(|pw| !pw.is_alive() || pw.dimensions() != (out_w & !1, out_h & !1));
            if needs_restart {
                self.pw_vcam = None;
                match PipeWireVirtualCam::start(out_w, out_h, out_fps, paused_img) {
                    Ok(pw) => self.pw_vcam = Some(pw),
                    Err(err) => {
                        last_err = Some(err.to_string());
                    }
                }
            } else if let Some(pw) = &self.pw_vcam {
                pw.set_paused_image(paused_img);
            }
        } else {
            self.pw_vcam = None;
        }

        // 3. Native Windows Virtual Camera (shared-memory publisher + DirectShow COM DLL)
        if cfg!(target_os = "windows") && spec.enable_native_vcam {
            let paused_img = spec
                .paused_image_path
                .as_deref()
                .filter(|p| !p.as_os_str().is_empty());
            let target_dims = ((out_w & !1).clamp(16, 1920), (out_h & !1).clamp(16, 1080));
            let needs_restart = self
                .win_vcam
                .as_ref()
                .is_none_or(|w| w.dimensions() != target_dims);
            if needs_restart {
                self.win_vcam = None;
                match WindowsVirtualCam::start(out_w, out_h, out_fps, paused_img) {
                    Ok(vcam) => {
                        self.last_vcam_frame_at = Instant::now();
                        self.win_vcam = Some(vcam);
                        if !is_windows_vcam_registered() {
                            last_err = Some(
                                "Streaming to shared memory, but lecam_vcam_win.dll is not registered yet. Run the LeCam installer or `regsvr32 lecam_vcam_win.dll` as Administrator."
                                    .to_owned(),
                            );
                        }
                    }
                    Err(err) => {
                        last_err = Some(err.to_string());
                    }
                }
            } else if let Some(vcam) = self.win_vcam.as_mut() {
                vcam.set_paused_image(paused_img);
            }
        } else {
            self.win_vcam = None;
        }

        // 4. Native macOS Virtual Camera (zero-entitlement Syphon IOSurface publisher for OBS Studio)
        if cfg!(target_os = "macos") && spec.enable_native_vcam {
            let paused_img = spec
                .paused_image_path
                .as_deref()
                .filter(|p| !p.as_os_str().is_empty());
            let target_dims = ((out_w & !1).clamp(16, 3840), (out_h & !1).clamp(16, 2160));
            let needs_restart = self
                .mac_vcam
                .as_ref()
                .is_none_or(|m| m.dimensions() != target_dims);
            if needs_restart {
                self.mac_vcam = None;
                match MacOsVirtualCam::start(out_w, out_h, out_fps, paused_img) {
                    Ok(vcam) => {
                        self.last_vcam_frame_at = Instant::now();
                        self.mac_vcam = Some(vcam);
                    }
                    Err(err) => {
                        last_err = Some(err.to_string());
                    }
                }
            } else if let Some(vcam) = self.mac_vcam.as_mut() {
                vcam.set_paused_image(paused_img);
            }
        } else {
            self.mac_vcam = None;
        }

        self.emit_vcam_state(last_err);
    }

    fn emit_vcam_state(&self, last_error: Option<String>) {
        let available_loopbacks = discover_v4l2loopback_devices()
            .into_iter()
            .map(|d| d.path)
            .collect();
        let chk = check_v4l2loopback_module();
        self.emit(Event::VcamStateChanged(VcamState {
            loopback_active: self
                .loopback_sink
                .as_ref()
                .map(|s| s.device_path().to_owned()),
            pipewire_active: self
                .pw_vcam
                .as_ref()
                .is_some_and(PipeWireVirtualCam::is_alive),
            native_vcam_active: self.win_vcam.is_some() || self.mac_vcam.is_some(),
            native_vcam_label: if cfg!(target_os = "windows") {
                "Windows Virtual Camera".to_owned()
            } else if cfg!(target_os = "macos") {
                "macOS Syphon / Camera Extension".to_owned()
            } else {
                String::new()
            },
            available_loopbacks,
            loopback_module_installed: chk.installed,
            kernel_release: chk.kernel_release,
            loopback_install_hint: chk.install_hint_cmd,
            paused: self.vcam_spec.paused,
            last_error,
        }));
    }

    fn handle_capture_event(&mut self, ev: CaptureEvent) {
        // Coalesce queued frames so processing never lags behind camera hardware
        let mut current = ev;
        while let Ok(newer) = self.cap_rx.try_recv() {
            match newer {
                CaptureEvent::Frame(f) => {
                    if matches!(current, CaptureEvent::Frame(_)) {
                        self.total_dropped += 1;
                        self.captured_in_window += 1;
                        current = CaptureEvent::Frame(f);
                    } else {
                        self.dispatch_non_frame_event(current);
                        current = CaptureEvent::Frame(f);
                    }
                }
                other => self.dispatch_non_frame_event(other),
            }
        }

        match current {
            CaptureEvent::Frame(frame) => self.process_captured_frame(frame),
            other => self.dispatch_non_frame_event(other),
        }
    }

    fn dispatch_non_frame_event(&mut self, ev: CaptureEvent) {
        match ev {
            CaptureEvent::ControlChanged { id, value, flags } => {
                if let Some(sess) = self.session.as_mut()
                    && let Some(c) = sess.controls.iter_mut().find(|c| c.id == id)
                {
                    c.value = value;
                    c.flags = flags;
                }
                self.emit(Event::ControlChanged { id, value, flags });
            }
            CaptureEvent::Error(msg) => self.emit(Event::Error(msg)),
            CaptureEvent::Frame(_) => {}
        }
    }

    fn process_captured_frame(&mut self, frame: Frame) {
        self.captured_in_window += 1;

        if let Some(meas) = self.fps_measure.as_mut() {
            meas.frames += 1;
            let elapsed = meas.started_at.elapsed();
            if elapsed >= meas.target_duration {
                let secs = elapsed.as_secs_f32().max(0.001);
                let fps = meas.frames as f32 / secs;
                let frames = meas.frames;
                self.fps_measure = None;
                self.emit(Event::MeasuredFpsResult {
                    measured_fps: fps,
                    duration_secs: secs,
                    frames,
                });
            }
        }

        // Sync live format metadata when dynamic sources (Phone Link / RTSP / HTTP-MJPEG) report
        // their real resolution/orientation so UI status and recording dimensions always match.
        let mut format_changed_ev = None;
        if let Some(sess) = self.session.as_mut()
            && frame.format.width >= 16
            && frame.format.height >= 16
            && (sess.active_format.width != frame.format.width
                || sess.active_format.height != frame.format.height
                || sess.active_format.fourcc != frame.format.fourcc)
        {
            sess.active_format.width = frame.format.width;
            sess.active_format.height = frame.format.height;
            sess.active_format.fourcc = frame.format.fourcc;
            format_changed_ev = Some(sess.active_format);
        }
        if let Some(new_fmt) = format_changed_ev {
            self.emit(Event::FormatChanged(new_fmt));
        }

        let Some(sess) = self.session.as_ref() else {
            return;
        };
        let effects = sess.config.last_effects.clone();
        let sw_controls = sess.sw_controls;

        let now = Instant::now();
        let snap_due = self
            .pending_snap
            .as_ref()
            .is_some_and(|p| now >= p.trigger_at && p.remaining_burst > 0);
        let snap_wants_effects = self
            .pending_snap
            .as_ref()
            .is_none_or(|p| p.spec.apply_effects);

        let rec_dims = self.recorder.as_ref().map(GstRecorder::dimensions);
        let need_recorder = rec_dims.is_some();
        let pw_active_fmt = self.pw_vcam.as_ref().filter(|p| p.is_alive()).map_or(
            PipeWireNegotiatedFormat::Idle,
            PipeWireVirtualCam::active_format,
        );
        let need_vcam = self.loopback_sink.is_some()
            || pw_active_fmt != PipeWireNegotiatedFormat::Idle
            || self.win_vcam.is_some()
            || self.mac_vcam.is_some();

        // When recording, always read back at the recorder's exact negotiated dimensions so
        // dynamic phone rotations or resolution changes never drop frames or yield 0-byte files.
        // When streaming to a virtual camera, match the active virtual camera sink's exact
        // negotiated dimensions so arbitrarily sized screenshots/images scale cleanly on GPU.
        let sink_size = if let Some((rw, rh)) = rec_dims {
            Some((rw.max(16), rh.max(16)))
        } else if need_vcam {
            let active_vcam_dims = self
                .pw_vcam
                .as_ref()
                .filter(|p| p.is_alive())
                .map(PipeWireVirtualCam::dimensions)
                .or_else(|| {
                    self.loopback_sink
                        .as_ref()
                        .map(V4l2LoopbackSink::dimensions)
                })
                .or_else(|| self.win_vcam.as_ref().map(WindowsVirtualCam::dimensions))
                .or_else(|| self.mac_vcam.as_ref().map(MacOsVirtualCam::dimensions));
            let (w, h) = active_vcam_dims.unwrap_or_else(|| {
                (
                    self.vcam_spec.output_width.unwrap_or(frame.format.width) & !1,
                    self.vcam_spec.output_height.unwrap_or(frame.format.height) & !1,
                )
            });
            Some((w.max(16), h.max(16)))
        } else {
            None
        };

        let need_cpu_preview = self.ui_blitter.is_none();
        let readback_bgra = need_cpu_preview || (snap_due && snap_wants_effects);
        let hist_due = self.histogram_enabled
            && self.last_histogram_at.elapsed() >= Duration::from_millis(100);
        let readback_assist = hist_due || self.pending_auto_wb;

        // Pull latest asynchronous AI results without ever blocking the preview frame loop
        let mut ai_err: Option<String> = None;
        let mut latest_matte = None;
        if let Some(ai) = &self.ai_worker {
            if let Some(err) = ai.take_error() {
                ai_err = Some(err);
            }
            if let Some(matte) = ai.latest_matte() {
                latest_matte = Some(matte);
            }
            if let Some(face_res) = ai.take_latest_faces() {
                self.auto_frame_tracker
                    .observe_faces(&face_res.faces, self.auto_frame);
            }
        }
        if let Some(err) = ai_err {
            self.emit(Event::Error(err));
        }

        let auto_frame_ptz =
            if self.auto_frame.enabled && self.ai_status.ultraface == ModelDownloadState::Ready {
                let ptz = self.auto_frame_tracker.step(self.auto_frame);
                Some((ptz.zoom, ptz.pan, ptz.tilt))
            } else {
                None
            };
        let readback_ai_size = self.ai_worker.is_some().then(|| {
            // Preserve the source frame's exact aspect ratio (e.g. 1280x720 -> 320x180,
            // 720x1280 portrait phone -> 180x320) so AI models see the full uncropped FOV.
            let fw = frame.format.width.max(32) as f32;
            let fh = frame.format.height.max(32) as f32;
            let scale = (320.0 / fw.max(fh)).min(1.0);
            let aw = (((fw * scale).round() as u32).clamp(32, 320)) & !1;
            let ah = (((fh * scale).round() as u32).clamp(32, 320)) & !1;
            (aw.max(32), ah.max(32))
        });

        // Process on GPU when available, otherwise use CPU fast-path
        if let Some(gpu) = self.gpu.as_mut() {
            if let Some(matte) = latest_matte {
                gpu.upload_ai_matte(matte.width, matte.height, &matte.data, matte.seq);
            }
            match gpu.process(ProcessRequest {
                frame: &frame,
                effects: &effects,
                sw_controls,
                auto_frame_ptz,
                zebra_enabled: self.zebra_enabled,
                readback_bgra,
                readback_bgra_preview_overlays: need_cpu_preview
                    && !(snap_due && snap_wants_effects),
                readback_sink_size: sink_size,
                readback_assist,
                readback_ai_size,
            }) {
                Ok(out) => {
                    self.ema_decode_ms = ema(self.ema_decode_ms, out.decode_ms);
                    self.ema_gpu_ms = ema(self.ema_gpu_ms, out.gpu_ms);
                    self.ema_readback_ms = ema(self.ema_readback_ms, out.readback_ms);

                    if let (Some((aw, ah, ai_bgra)), Some(ai)) = (out.bgra_ai, &self.ai_worker) {
                        ai.submit_frame(aw, ah, ai_bgra, frame.seq);
                    }

                    if let Some(blitter) = &self.ui_blitter {
                        self.preview.publish(PreviewFrame::Gpu {
                            frame: out.shared_preview,
                            blitter: blitter.clone(),
                        });
                    } else if let Some((w, h, ref bgra)) = out.bgra_full {
                        self.preview.publish(PreviewFrame::CpuBgra {
                            width: w,
                            height: h,
                            bgra: Arc::new(bgra.clone()),
                            seq: frame.seq,
                        });
                    }

                    if snap_due {
                        self.fulfill_snapshot(&frame, out.bgra_full.as_ref());
                    }

                    if let Some((sw, sh, ref sink_bgra)) = out.bgra_sink {
                        self.fanout_cpu_sinks(sink_bgra, sw, sh, frame.ts);
                    }
                    if let Some(ref assist_bgra) = out.bgra_assist {
                        if hist_due {
                            self.last_histogram_at = Instant::now();
                            let bins = compute_luma_histogram_bgra(assist_bgra);
                            self.emit(Event::HistogramUpdated(bins.to_vec()));
                        }
                        if self.pending_auto_wb {
                            self.pending_auto_wb = false;
                            self.apply_auto_white_balance(assist_bgra);
                        }
                    }
                    self.output_in_window += 1;
                    self.update_latency_ema(frame.ts);
                    return;
                }
                Err(err) => {
                    tracing::warn!("GPU frame processing error: {err}");
                }
            }
        }

        // CPU fast-path fallback (M1 / pre-window / headless without Vulkan)
        let t0 = Instant::now();
        let mut bgra = std::mem::take(&mut self.cpu_bgra_scratch);
        if let Ok((w, h)) = cpu_frame_to_bgra(&mut self.cpu_decoder, &frame, &mut bgra) {
            let dec_ms = t0.elapsed().as_secs_f32() * 1000.0;
            self.ema_decode_ms = ema(self.ema_decode_ms, dec_ms);
            self.ema_gpu_ms = 0.0;
            self.ema_readback_ms = 0.0;

            if hist_due {
                self.last_histogram_at = Instant::now();
                let bins = compute_luma_histogram_bgra(&bgra);
                self.emit(Event::HistogramUpdated(bins.to_vec()));
            }
            if self.pending_auto_wb {
                self.pending_auto_wb = false;
                self.apply_auto_white_balance(&bgra);
            }

            if snap_due {
                let tuple = (w, h, bgra.clone());
                self.fulfill_snapshot(&frame, Some(&tuple));
            }
            if need_recorder || need_vcam {
                self.fanout_cpu_sinks(&bgra, w, h, frame.ts);
            }
            self.preview.publish(PreviewFrame::CpuBgra {
                width: w,
                height: h,
                bgra: Arc::new(bgra.clone()),
                seq: frame.seq,
            });
            self.output_in_window += 1;
            self.update_latency_ema(frame.ts);
        }
        self.cpu_bgra_scratch = bgra;
    }

    fn fulfill_snapshot(
        &mut self,
        raw_frame: &Frame,
        processed_bgra: Option<&(u32, u32, Vec<u8>)>,
    ) {
        let Some(mut pending) = self.pending_snap.take() else {
            return;
        };
        let out_dir = pending
            .spec
            .output_dir
            .clone()
            .unwrap_or_else(ConfigStore::default_pictures_dir);

        let save_res = if pending.spec.apply_effects
            && let Some((w, h, bgra)) = processed_bgra
        {
            save_snapshot_bgra(
                bgra,
                *w,
                *h,
                pending.spec.format,
                &out_dir,
                pending.spec.copy_to_clipboard,
            )
        } else {
            let mut raw_bgra = Vec::new();
            match cpu_frame_to_bgra(&mut self.cpu_decoder, raw_frame, &mut raw_bgra) {
                Ok((w, h)) => save_snapshot_bgra(
                    &raw_bgra,
                    w,
                    h,
                    pending.spec.format,
                    &out_dir,
                    pending.spec.copy_to_clipboard,
                ),
                Err(e) => Err(e),
            }
        };

        match save_res {
            Ok(path) => self.emit(Event::SnapshotSaved(path)),
            Err(err) => self.emit(Event::Error(format!("Snapshot failed: {err}"))),
        }

        pending.remaining_burst = pending.remaining_burst.saturating_sub(1);
        if pending.remaining_burst > 0 {
            pending.trigger_at = Instant::now() + Duration::from_millis(180);
            self.pending_snap = Some(pending);
        }
    }

    fn fanout_cpu_sinks(&mut self, bgra: &[u8], width: u32, height: u32, ts: Duration) {
        let mut nv12_ready = false;
        if let Some(rec) = &self.recorder {
            bgra_to_nv12(bgra, width, height, &mut self.nv12_scratch);
            nv12_ready = true;
            rec.submit_frame(VideoRecordFrame {
                nv12: self.nv12_scratch.clone(),
                width: width & !1,
                height: height & !1,
                capture_ts: ts,
            });
        }

        let has_loopback = self.loopback_sink.is_some();
        let has_win_vcam = self.win_vcam.is_some();
        let has_mac_vcam = self.mac_vcam.is_some();
        let pw_fmt = self.pw_vcam.as_ref().filter(|p| p.is_alive()).map_or(
            PipeWireNegotiatedFormat::Idle,
            PipeWireVirtualCam::active_format,
        );

        if has_loopback || has_win_vcam || has_mac_vcam || pw_fmt != PipeWireNegotiatedFormat::Idle
        {
            let need_yuyv = has_loopback || pw_fmt == PipeWireNegotiatedFormat::Yuy2;
            if need_yuyv {
                bgra_to_yuyv(bgra, width, height, &mut self.yuyv_scratch);
            }
            if pw_fmt == PipeWireNegotiatedFormat::Nv12 && !nv12_ready {
                bgra_to_nv12(bgra, width, height, &mut self.nv12_scratch);
            }

            let paused = self.vcam_spec.paused;
            if let Some(lb) = self.loopback_sink.as_mut() {
                if let Err(err) = lb.write_yuyv(&self.yuyv_scratch, width, height, paused) {
                    tracing::warn!("v4l2loopback write error: {err}");
                } else {
                    self.last_vcam_frame_at = Instant::now();
                }
            }
            if let Some(wv) = self.win_vcam.as_mut() {
                wv.push_bgra(bgra, width, height, paused);
                self.last_vcam_frame_at = Instant::now();
            }
            if let Some(mv) = self.mac_vcam.as_mut() {
                mv.push_bgra(bgra, width, height, paused);
                self.last_vcam_frame_at = Instant::now();
            }
            if pw_fmt != PipeWireNegotiatedFormat::Idle
                && let Some(pw) = &self.pw_vcam
            {
                pw.push_frame(
                    (pw_fmt == PipeWireNegotiatedFormat::Bgra).then_some(bgra),
                    (pw_fmt == PipeWireNegotiatedFormat::Yuy2)
                        .then_some(self.yuyv_scratch.as_slice()),
                    (pw_fmt == PipeWireNegotiatedFormat::Nv12)
                        .then_some(self.nv12_scratch.as_slice()),
                    paused,
                );
            }
        }
    }

    fn update_latency_ema(&mut self, capture_ts: Duration) {
        let now = lecam_capture::monotonic_now();
        if now >= capture_ts {
            let lat_ms = (now - capture_ts).as_secs_f32() * 1000.0;
            if lat_ms < 5_000.0 {
                self.ema_latency_ms = ema(self.ema_latency_ms, lat_ms);
            }
        }
    }

    fn on_periodic_tick(&mut self) {
        // 1. Expire warm device cache after 2.5 seconds
        if self
            .warm_device
            .as_ref()
            .is_some_and(|w| w.parked_at.elapsed() >= Duration::from_millis(2500))
        {
            self.warm_device = None;
        }

        // 1b. Monitor Phone Link client connections and auto-expose / open the phone feed
        if let Some(srv) = &self.phone_server {
            let cur = self.phone_hub.connected_clients();
            if cur != self.last_phone_clients {
                let newly_connected = cur > self.last_phone_clients;
                self.last_phone_clients = cur;
                self.emit(Event::PhoneLinkStateChanged(srv.state(None)));
                self.refresh_devices();
                if newly_connected
                    && self
                        .session
                        .as_ref()
                        .is_none_or(|s| s.device.info().id.as_str() != PHONE_LINK_DEVICE_ID)
                {
                    self.open_device(DeviceId::new(PHONE_LINK_DEVICE_ID));
                }
            }
        }

        // 1c. Monitor RTMP push ingest publishers (Larix Broadcaster / OBS / Moblin)
        if let Some(srv) = &self.rtmp_server {
            let cur = self.rtmp_hub.publishers();
            if cur != self.last_rtmp_publishers {
                let newly_connected = cur > self.last_rtmp_publishers;
                self.last_rtmp_publishers = cur;
                self.emit(Event::RtmpIngestStateChanged(srv.state(None)));
                self.refresh_devices();
                if newly_connected
                    && self
                        .session
                        .as_ref()
                        .is_none_or(|s| s.device.info().id.as_str() != RTMP_INGEST_DEVICE_ID)
                {
                    self.open_device(DeviceId::new(RTMP_INGEST_DEVICE_ID));
                }
            }
        }

        // 2. Check hot-reloaded user shaders
        if let Some(w) = &self.shader_watcher {
            let (shader_gen, _) = w.snapshot();
            if shader_gen != self.last_shader_gen {
                self.emit_effects_catalog();
            }
        }

        // 3. Emit snapshot countdown ticks
        let mut announce = None;
        if let Some(p) = self.pending_snap.as_mut() {
            let now = Instant::now();
            if p.trigger_at > now {
                let secs_left = (p.trigger_at - now).as_secs() as u32 + 1;
                if secs_left != p.last_announced_sec {
                    p.last_announced_sec = secs_left;
                    announce = Some(secs_left);
                }
            }
        }
        if let Some(s) = announce {
            self.emit(Event::SnapshotCountdown(s));
        }

        // 4. Keep feeding v4l2loopback / Windows VCam with keep-alive frames whenever the camera is
        // closed, paused, or switching modes so browsers and OBS never time out.
        if let Some(lb) = self.loopback_sink.as_mut()
            && (self.session.is_none()
                || self.last_vcam_frame_at.elapsed() >= Duration::from_millis(200))
        {
            let _ = lb.write_keepalive(self.session.is_none() || self.vcam_spec.paused);
            self.last_vcam_frame_at = Instant::now();
        }
        if let Some(wv) = self.win_vcam.as_mut()
            && (self.session.is_none()
                || self.last_vcam_frame_at.elapsed() >= Duration::from_millis(200))
        {
            wv.push_keepalive(self.session.is_none() || self.vcam_spec.paused);
            self.last_vcam_frame_at = Instant::now();
        }
        if let Some(mv) = self.mac_vcam.as_mut()
            && (self.session.is_none()
                || self.last_vcam_frame_at.elapsed() >= Duration::from_millis(200))
        {
            mv.push_keepalive(self.session.is_none() || self.vcam_spec.paused);
            self.last_vcam_frame_at = Instant::now();
        }

        // 5. Emit recorder state & 1 Hz pipeline stats
        if let Some(rec) = &self.recorder {
            self.emit(Event::RecordingStateChanged(rec.state()));
        }

        let elapsed = self.stats_window_start.elapsed();
        if elapsed >= Duration::from_millis(950) {
            let secs = elapsed.as_secs_f32().max(0.001);
            let capture_fps = self.captured_in_window as f32 / secs;
            let output_fps = self.output_in_window as f32 / secs;
            self.captured_in_window = 0;
            self.output_in_window = 0;
            self.stats_window_start = Instant::now();

            let audio_level_db = self
                .recorder
                .as_ref()
                .map(GstRecorder::mic_level_db)
                .or_else(|| self.mic_monitor.as_ref().map(MicLevelMonitor::level_db))
                .unwrap_or(-60.0);

            self.emit(Event::Stats(PipelineStats {
                capture_fps,
                output_fps,
                dropped_frames: self.total_dropped,
                decode_ms: self.ema_decode_ms,
                gpu_ms: self.ema_gpu_ms,
                readback_ms: self.ema_readback_ms,
                latency_ms: self.ema_latency_ms,
                gpu_zero_copy: self.ui_blitter.is_some(),
                audio_level_db,
            }));
        }
    }

    fn build_ipc_status(&self) -> IpcStatus {
        let user_list = self
            .shader_watcher
            .as_ref()
            .map(|w| w.snapshot().1)
            .unwrap_or_default();
        let catalog = full_effects_catalog(&user_list);
        let (rec_active, rec_paused, rec_elapsed) = match self.recorder.as_ref().map(|r| r.state())
        {
            Some(RecordingState::Active {
                elapsed_ms, paused, ..
            }) => (true, paused, elapsed_ms),
            _ => (false, false, 0),
        };
        let (device_id, device_name, device_backend, active_format, active_preset, effects) =
            if let Some(sess) = &self.session {
                let info = sess.device.info();
                let fx = sess
                    .config
                    .last_effects
                    .nodes
                    .iter()
                    .map(|n| {
                        let name = catalog
                            .iter()
                            .find(|m| m.id == n.effect_id)
                            .map_or_else(|| n.effect_id.clone(), |m| m.name.clone());
                        IpcEffectSummary {
                            id: n.effect_id.clone(),
                            name,
                            enabled: n.enabled,
                        }
                    })
                    .collect();
                (
                    Some(info.id.to_string()),
                    Some(info.name.clone()),
                    Some(format!("{:?}", info.backend)),
                    Some(sess.active_format.to_string()),
                    sess.config.active_preset.clone(),
                    fx,
                )
            } else {
                (None, None, None, None, None, Vec::new())
            };

        let elapsed = self.stats_window_start.elapsed().as_secs_f32().max(0.05);
        IpcStatus {
            socket_path: self
                .ipc_socket_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            camera_connected: self.session.is_some(),
            device_id,
            device_name,
            device_backend,
            active_format,
            capture_fps: self.captured_in_window as f32 / elapsed,
            output_fps: self.output_in_window as f32 / elapsed,
            latency_ms: self.ema_latency_ms,
            gpu_ms: self.ema_gpu_ms,
            recording_active: rec_active,
            recording_paused: rec_paused,
            recording_elapsed_ms: rec_elapsed,
            vcam_pipewire_active: self.pw_vcam.is_some(),
            vcam_loopback_active: self
                .loopback_sink
                .as_ref()
                .map(|s| s.device_path().to_owned()),
            vcam_paused: self.vcam_spec.paused,
            active_preset,
            active_profile: self.settings.active_profile.clone(),
            auto_frame_enabled: self.auto_frame.enabled,
            effects,
        }
    }

    fn sync_ai_worker(&mut self) {
        let want_seg = self.ai_status.selfie_seg == ModelDownloadState::Ready
            && self.session.as_ref().is_some_and(|s| {
                s.config
                    .last_effects
                    .nodes
                    .iter()
                    .any(|n| n.enabled && n.effect_id == "background_matte")
            });
        let want_face =
            self.auto_frame.enabled && self.ai_status.ultraface == ModelDownloadState::Ready;
        let demand = AiWorkerDemand {
            run_segmentation: want_seg,
            run_face_tracking: want_face,
        };

        if !want_seg && !want_face {
            self.ai_worker = None;
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.clear_ai_resources();
            }
            self.auto_frame_tracker.reset();
            return;
        }

        if let Some(worker) = &self.ai_worker {
            worker.set_demand(demand);
        } else {
            match AiWorkerHandle::spawn(self.models_dir.clone(), demand) {
                Ok(worker) => {
                    self.ai_worker = Some(worker);
                }
                Err(err) => {
                    self.emit(Event::Error(format!("Failed starting AI worker: {err}")));
                }
            }
        }
    }

    fn start_ai_model_download(&mut self, kind: AiModelKind) {
        let state_slot = match kind {
            AiModelKind::SelfieSegmentation => &mut self.ai_status.selfie_seg,
            AiModelKind::UltraFace320 => &mut self.ai_status.ultraface,
        };
        if matches!(
            state_slot,
            ModelDownloadState::Downloading | ModelDownloadState::Ready
        ) {
            return;
        }
        *state_slot = ModelDownloadState::Downloading;
        self.emit(Event::AiModelsStatusChanged(self.ai_status.clone()));

        let dir = self.models_dir.clone();
        let tx = self.ai_dl_tx.clone();
        let _ = thread::Builder::new()
            .name("lecam-ai-download".to_owned())
            .spawn(move || {
                let res = download_and_verify_model(&dir, kind).map_err(|e| e.to_string());
                let _ = tx.send((kind, res));
            });
    }

    fn handle_ai_download_finished(
        &mut self,
        kind: AiModelKind,
        res: std::result::Result<PathBuf, String>,
    ) {
        let spec = model_spec(kind);
        match res {
            Ok(_) => {
                match kind {
                    AiModelKind::SelfieSegmentation => {
                        self.ai_status.selfie_seg = ModelDownloadState::Ready;
                    }
                    AiModelKind::UltraFace320 => {
                        self.ai_status.ultraface = ModelDownloadState::Ready;
                    }
                }
                self.emit(Event::AiModelsStatusChanged(self.ai_status.clone()));
                self.emit(Event::InfoMessage(format!(
                    "{} downloaded & verified (SHA-256 OK)",
                    spec.display_name
                )));
                self.sync_ai_worker();
            }
            Err(err) => {
                match kind {
                    AiModelKind::SelfieSegmentation => {
                        self.ai_status.selfie_seg = ModelDownloadState::Error(err.clone());
                    }
                    AiModelKind::UltraFace320 => {
                        self.ai_status.ultraface = ModelDownloadState::Error(err.clone());
                    }
                }
                self.emit(Event::AiModelsStatusChanged(self.ai_status.clone()));
                self.emit(Event::Error(format!(
                    "Failed downloading {}: {err}",
                    spec.display_name
                )));
            }
        }
    }

    fn handle_ipc_request(&mut self, req: IpcRequest) -> IpcResponse {
        match req {
            IpcRequest::Status => IpcResponse::ok_status(self.build_ipc_status()),
            IpcRequest::Snapshot => {
                if self.session.is_none() {
                    return IpcResponse::err("No active camera to take a snapshot");
                }
                let spec = self.settings.snapshot.clone();
                self.handle_command(Command::TakeSnapshot(spec));
                IpcResponse::ok_msg("Snapshot triggered")
            }
            IpcRequest::ToggleRecord => {
                if self.recorder.is_some() {
                    self.handle_command(Command::StopRecording);
                    IpcResponse::ok_msg("Recording stopped")
                } else if self.session.is_none() {
                    IpcResponse::err("No active camera to record")
                } else {
                    let spec = self.settings.record.clone();
                    self.handle_command(Command::StartRecording(spec));
                    IpcResponse::ok_msg("Recording started")
                }
            }
            IpcRequest::RecordStart => {
                if self.recorder.is_some() {
                    return IpcResponse::ok_msg("Recording already active");
                }
                if self.session.is_none() {
                    return IpcResponse::err("No active camera to record");
                }
                let spec = self.settings.record.clone();
                self.handle_command(Command::StartRecording(spec));
                IpcResponse::ok_msg("Recording started")
            }
            IpcRequest::RecordStop => {
                if self.recorder.is_none() {
                    return IpcResponse::ok_msg("No active recording");
                }
                self.handle_command(Command::StopRecording);
                IpcResponse::ok_msg("Recording stopped")
            }
            IpcRequest::RecordPause { paused } => {
                if self.recorder.is_none() {
                    return IpcResponse::err("No active recording to pause or resume");
                }
                self.handle_command(Command::PauseRecording(paused));
                IpcResponse::ok_msg(if paused {
                    "Recording paused"
                } else {
                    "Recording resumed"
                })
            }
            IpcRequest::ToggleVcam => {
                let any_on = self.vcam_spec.enable_pipewire
                    || self.vcam_spec.enable_v4l2loopback
                    || self.vcam_spec.enable_native_vcam;
                let mut next = self.vcam_spec.clone();
                if any_on {
                    next.enable_pipewire = false;
                    next.enable_v4l2loopback = false;
                    next.enable_native_vcam = false;
                } else if cfg!(target_os = "linux") {
                    next.enable_pipewire = true;
                    if !discover_v4l2loopback_devices().is_empty() {
                        next.enable_v4l2loopback = true;
                    }
                } else {
                    next.enable_native_vcam = true;
                }
                self.configure_virtual_cam(next.clone());
                self.emit(Event::VcamSpecSynced(next));
                IpcResponse::ok_msg(if any_on {
                    "Virtual camera stopped"
                } else {
                    "Virtual camera started"
                })
            }
            IpcRequest::VcamPause { paused } => {
                let any_on = self.vcam_spec.enable_pipewire
                    || self.vcam_spec.enable_v4l2loopback
                    || self.vcam_spec.enable_native_vcam;
                if !any_on {
                    return IpcResponse::err("Virtual camera is not running");
                }
                let mut next = self.vcam_spec.clone();
                next.paused = paused;
                self.configure_virtual_cam(next.clone());
                self.emit(Event::VcamSpecSynced(next));
                IpcResponse::ok_msg(if paused {
                    "Virtual camera paused (privacy slate)"
                } else {
                    "Virtual camera resumed"
                })
            }
            IpcRequest::ApplyPreset { preset_id } => {
                let Some(sess) = &self.session else {
                    return IpcResponse::err("No active camera");
                };
                let target_id = sess
                    .config
                    .presets
                    .values()
                    .find(|p| {
                        p.id.eq_ignore_ascii_case(&preset_id)
                            || p.name.eq_ignore_ascii_case(&preset_id)
                    })
                    .map(|p| p.id.clone());
                let Some(resolved) = target_id else {
                    return IpcResponse::err(format!("Preset '{preset_id}' not found"));
                };
                self.apply_preset(&resolved);
                IpcResponse::ok_msg(format!("Applied preset '{resolved}'"))
            }
            IpcRequest::ActivateProfile { profile_id } => {
                let resolved = match profile_id {
                    None => None,
                    Some(req_id) => {
                        let found = self
                            .profiles
                            .iter()
                            .find(|p| {
                                p.id.eq_ignore_ascii_case(&req_id)
                                    || p.name.eq_ignore_ascii_case(&req_id)
                            })
                            .map(|p| p.id.clone());
                        if found.is_none() {
                            return IpcResponse::err(format!("Profile '{req_id}' not found"));
                        }
                        found
                    }
                };
                self.handle_command(Command::ActivateProfile(resolved.clone()));
                IpcResponse::ok_msg(match resolved {
                    Some(id) => format!("Activated profile '{id}'"),
                    None => "Cleared active profile".to_owned(),
                })
            }
            IpcRequest::EffectState { effect_id, mode } => {
                let user_list = self
                    .shader_watcher
                    .as_ref()
                    .map(|w| w.snapshot().1)
                    .unwrap_or_default();
                let catalog = full_effects_catalog(&user_list);
                let Some(sess) = self.session.as_mut() else {
                    return IpcResponse::err("No active camera");
                };
                if let Some(node) = sess
                    .config
                    .last_effects
                    .nodes
                    .iter_mut()
                    .find(|n| n.effect_id.eq_ignore_ascii_case(&effect_id))
                {
                    let next_enabled = match mode {
                        EffectToggleMode::On => true,
                        EffectToggleMode::Off => false,
                        EffectToggleMode::Toggle => !node.enabled,
                    };
                    node.enabled = next_enabled;
                    let chain = sess.config.last_effects.clone();
                    let _ = self.store.save_device(&sess.config);
                    self.emit(Event::EffectsChainChanged(chain));
                    self.sync_ai_worker();
                    IpcResponse::ok_msg(format!(
                        "Effect '{}' {}",
                        effect_id,
                        if next_enabled { "enabled" } else { "disabled" }
                    ))
                } else if matches!(mode, EffectToggleMode::On | EffectToggleMode::Toggle) {
                    let Some(meta) = catalog.iter().find(|m| {
                        m.id.eq_ignore_ascii_case(&effect_id)
                            || m.name.eq_ignore_ascii_case(&effect_id)
                    }) else {
                        return IpcResponse::err(format!(
                            "Unknown effect '{effect_id}' (not in catalog)"
                        ));
                    };
                    let next_id = sess
                        .config
                        .last_effects
                        .nodes
                        .iter()
                        .map(|n| n.instance_id)
                        .max()
                        .unwrap_or(100)
                        + 1;
                    sess.config
                        .last_effects
                        .nodes
                        .push(EffectNodeSpec::new(next_id, meta));
                    let chain = sess.config.last_effects.clone();
                    let _ = self.store.save_device(&sess.config);
                    self.emit(Event::EffectsChainChanged(chain));
                    self.sync_ai_worker();
                    IpcResponse::ok_msg(format!("Added and enabled effect '{}'", meta.id))
                } else {
                    IpcResponse::ok_msg(format!("Effect '{effect_id}' is already off"))
                }
            }
            IpcRequest::AutoFrame { mode } => {
                let next_on = match mode {
                    EffectToggleMode::On => true,
                    EffectToggleMode::Off => false,
                    EffectToggleMode::Toggle => !self.auto_frame.enabled,
                };
                if next_on && self.ai_status.ultraface != ModelDownloadState::Ready {
                    return IpcResponse::err(
                        "UltraFace model not downloaded yet — download it in LeCam Camera tab or Settings → AI Models",
                    );
                }
                self.auto_frame.enabled = next_on;
                self.settings.auto_frame.enabled = next_on;
                self.save_settings_if_enabled();
                if !next_on {
                    self.auto_frame_tracker.reset();
                }
                self.emit(Event::AutoFrameConfigSynced(self.auto_frame));
                self.sync_ai_worker();
                IpcResponse::ok_msg(if next_on {
                    "Smart Auto-Framing enabled"
                } else {
                    "Smart Auto-Framing disabled"
                })
            }
            IpcRequest::CameraRelease => {
                if self.session.is_none() {
                    return IpcResponse::ok_msg("Camera already released");
                }
                self.close_current_device(false);
                IpcResponse::ok_msg("Camera released")
            }
            IpcRequest::CameraReconnect => {
                if self.session.is_some() {
                    return IpcResponse::ok_msg("Camera already connected");
                }
                let target = self.settings.last_device_id.clone().or_else(|| {
                    self.devices
                        .iter()
                        .find(|d| !d.is_loopback)
                        .or_else(|| self.devices.first())
                        .map(|d| d.id.clone())
                });
                let Some(id) = target else {
                    return IpcResponse::err("No camera available to reconnect");
                };
                self.open_device(id.clone());
                IpcResponse::ok_msg(format!("Reconnected camera '{id}'"))
            }
        }
    }
}

fn apply_sw_control(sw: &mut SoftwareControls, id: u32, val: i64) -> i64 {
    match id {
        SW_CTRL_ZOOM => {
            sw.zoom_pct = val.clamp(100, 400);
            sw.zoom_pct
        }
        SW_CTRL_PAN => {
            sw.pan_pct = val.clamp(-100, 100);
            sw.pan_pct
        }
        SW_CTRL_TILT => {
            sw.tilt_pct = val.clamp(-100, 100);
            sw.tilt_pct
        }
        SW_CTRL_WB_TEMP => {
            sw.wb_temp_k = val.clamp(2500, 8500);
            sw.wb_temp_k
        }
        SW_CTRL_BRIGHTNESS => {
            sw.brightness_pct = val.clamp(-100, 100);
            sw.brightness_pct
        }
        _ => val,
    }
}

#[inline]
fn ema(prev: f32, sample: f32) -> f32 {
    if prev <= 0.0001 {
        sample
    } else {
        prev * 0.8 + sample * 0.2
    }
}

#[cfg(test)]
mod tests {
    use lecam_capture::SYNTHETIC_DEVICE_ID;

    use super::*;

    #[test]
    fn headless_engine_streams_synthetic_camera_and_saves_snapshot() {
        let dir = std::env::temp_dir().join(format!("lecam-engine-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = ConfigStore::at_dir(&dir).expect("config store");

        let mut engine = EngineHandle::spawn(EngineOptions {
            include_synthetic_camera: true,
            config_store: Some(store),
            initial_gpu: None,
            auto_open_first_device: false,
            persist_settings: false,
            enable_ipc: false,
            ipc_socket_path: None,
        })
        .expect("spawn engine");

        engine.send(Command::OpenDevice(DeviceId::new(SYNTHETIC_DEVICE_ID)));

        let mut opened = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(Event::Opened(ev)) = engine.events().recv_timeout(Duration::from_millis(200))
                && ev.device.id.as_str() == SYNTHETIC_DEVICE_ID
            {
                opened = true;
                break;
            }
        }
        assert!(opened, "expected Event::Opened for synthetic camera");

        // Request a snapshot into temp dir
        let snap_dir = dir.join("snaps");
        engine.send(Command::TakeSnapshot(SnapshotSpec {
            output_dir: Some(snap_dir),
            ..Default::default()
        }));

        let mut saved_path = None;
        let snap_deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < snap_deadline {
            if let Ok(Event::SnapshotSaved(p)) =
                engine.events().recv_timeout(Duration::from_millis(200))
            {
                saved_path = Some(p);
                break;
            }
        }
        let path = saved_path.expect("expected SnapshotSaved event");
        assert!(path.exists());

        engine.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn ipc_socket_round_trip_and_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("lecam-ipc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = ConfigStore::at_dir(&dir).expect("config store");
        let sock_path = dir.join("lecam-test.sock");

        let engine = EngineHandle::spawn(EngineOptions {
            include_synthetic_camera: true,
            config_store: Some(store),
            initial_gpu: None,
            auto_open_first_device: false,
            persist_settings: false,
            enable_ipc: true,
            ipc_socket_path: Some(sock_path.clone()),
        })
        .expect("spawn engine with IPC");

        // Verify socket exists with 0600 user-private mode
        let meta = std::fs::metadata(&sock_path).expect("socket file created");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);

        engine.send(Command::OpenDevice(DeviceId::new(SYNTHETIC_DEVICE_ID)));
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(Event::Opened(_)) = engine.events().recv_timeout(Duration::from_millis(150)) {
                break;
            }
        }

        // Status query over Unix socket
        let st_resp = send_ipc_request(&sock_path, &IpcRequest::Status).expect("status ipc");
        assert!(st_resp.ok);
        let st = st_resp.status.expect("status payload");
        assert!(st.camera_connected);
        assert_eq!(st.device_id.as_deref(), Some(SYNTHETIC_DEVICE_ID));

        // Toggle an effect on and off via IPC
        let fx_on = send_ipc_request(
            &sock_path,
            &IpcRequest::EffectState {
                effect_id: "vignette".to_owned(),
                mode: EffectToggleMode::On,
            },
        )
        .expect("effect on ipc");
        assert!(fx_on.ok);

        let st2 = send_ipc_request(&sock_path, &IpcRequest::Status)
            .expect("status2")
            .status
            .expect("status payload");
        assert!(st2.effects.iter().any(|e| e.id == "vignette" && e.enabled));

        let fx_off = send_ipc_request(
            &sock_path,
            &IpcRequest::EffectState {
                effect_id: "vignette".to_owned(),
                mode: EffectToggleMode::Off,
            },
        )
        .expect("effect off ipc");
        assert!(fx_off.ok);

        // Clean shutdown removes the socket file
        drop(engine);
        assert!(!sock_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn ipc_named_pipe_round_trip() {
        let dir = std::env::temp_dir().join(format!("lecam-win-ipc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = ConfigStore::at_dir(&dir).expect("config store");
        let pipe_path = PathBuf::from(format!(r"\\.\pipe\lecam-test-{}", std::process::id()));

        let engine = EngineHandle::spawn(EngineOptions {
            include_synthetic_camera: true,
            config_store: Some(store),
            initial_gpu: None,
            auto_open_first_device: false,
            persist_settings: false,
            enable_ipc: true,
            ipc_socket_path: Some(pipe_path.clone()),
        })
        .expect("spawn engine with Named Pipe IPC");

        engine.send(Command::OpenDevice(DeviceId::new(SYNTHETIC_DEVICE_ID)));
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(Event::Opened(_)) = engine.events().recv_timeout(Duration::from_millis(150)) {
                break;
            }
        }

        let st_resp = send_ipc_request(&pipe_path, &IpcRequest::Status).expect("status pipe ipc");
        assert!(st_resp.ok);
        let st = st_resp.status.expect("status payload");
        assert!(st.camera_connected);
        assert_eq!(st.device_id.as_deref(), Some(SYNTHETIC_DEVICE_ID));

        drop(engine);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
