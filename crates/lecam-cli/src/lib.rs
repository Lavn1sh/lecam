use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use lecam_capture::{CaptureBackend, CompositeCaptureBackend, SYNTHETIC_DEVICE_ID};
use lecam_core::{
    ContainerFormat, ControlDesc, DeviceId, RecordSpec, SnapshotFormat, SnapshotSpec, VcamSpec,
    VideoCodecPref, choose_preferred_format,
};
use lecam_engine::{
    Command, EffectToggleMode, EngineHandle, EngineOptions, Event, IpcRequest,
    default_ipc_socket_path, send_ipc_request,
};
use lecam_gpu::GpuInit;
use lecam_output::{
    check_v4l2loopback_module, discover_v4l2loopback_devices, enumerate_audio_sources,
};

#[derive(Parser)]
#[command(
    name = "lecam-cli",
    version,
    about = "Headless CLI and benchmark tool for LeCam"
)]
struct Cli {
    /// Output machine-readable JSON where supported
    #[arg(long, global = true)]
    json: bool,

    /// Include the synthetic test-pattern generator camera
    #[arg(long, global = true)]
    synthetic: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    /// List available cameras and v4l2loopback virtual devices
    Devices,
    /// Inspect detailed capabilities, supported formats, and controls of a camera
    Inspect {
        /// Device ID or path (e.g. /dev/video0). Defaults to the first camera.
        #[arg(short, long)]
        device: Option<String>,
    },
    /// Set a camera control by slug or hex/decimal ID
    SetControl {
        #[arg(short, long)]
        device: Option<String>,
        control: String,
        value: i64,
    },
    /// Capture a single snapshot image from a camera
    Snapshot {
        #[arg(short, long)]
        device: Option<String>,
        #[arg(short, long)]
        out_dir: Option<PathBuf>,
    },
    /// Record a video clip (with optional microphone audio) for N seconds
    Record {
        #[arg(short, long)]
        device: Option<String>,
        #[arg(short, long, default_value_t = 3)]
        seconds: u64,
        #[arg(short, long)]
        out_dir: Option<PathBuf>,
        #[arg(long)]
        no_audio: bool,
        /// Enable real-time microphone noise gate & high-pass filter
        #[arg(long)]
        denoise: bool,
        /// Microphone noise gate threshold in dBFS (e.g. -38)
        #[arg(long, default_value_t = -38, allow_hyphen_values = true)]
        noise_threshold: i32,
    },
    /// Stream headless virtual camera (PipeWire and/or v4l2loopback) for N seconds
    Vcam {
        #[arg(short, long)]
        device: Option<String>,
        #[arg(short, long, default_value_t = 10)]
        seconds: u64,
        #[arg(long)]
        loopback: bool,
        /// Self-test by connecting a live PipeWire client (`pipewiresrc`) and pulling 5 frames
        #[arg(long)]
        verify_consumer: bool,
    },
    /// Run a headless capture + GPU pipeline benchmark
    Bench {
        #[arg(short, long)]
        device: Option<String>,
        #[arg(short, long, default_value_t = 5)]
        seconds: u64,
        /// Disable headless wgpu and benchmark CPU decode/convert only
        #[arg(long)]
        cpu_only: bool,
    },
    /// Remote-control a running LeCam GUI instance over its Unix IPC socket
    Ctl {
        /// Override the IPC socket path (defaults to $XDG_RUNTIME_DIR/lecam.sock)
        #[arg(long)]
        socket: Option<PathBuf>,
        #[command(subcommand)]
        action: CtlCommand,
    },
}

#[derive(Subcommand)]
pub enum CtlCommand {
    /// Query live camera, FPS, recording, virtual camera, and effect status
    Status,
    /// Trigger a snapshot using the current snapshot settings
    Snapshot,
    /// Toggle video recording on or off
    ToggleRecord,
    /// Control video recording explicitly (`start`, `stop`, `pause`, `resume`)
    Record {
        #[command(subcommand)]
        action: RecordCtlAction,
    },
    /// Toggle the virtual camera on or off
    ToggleVcam,
    /// Pause or resume the virtual camera privacy slate (`pause`, `resume`)
    Vcam {
        #[command(subcommand)]
        action: VcamCtlAction,
    },
    /// Apply a camera preset by ID or name
    Preset { preset_id: String },
    /// Activate a scene profile by ID or name (pass `none` or `off` to clear)
    Profile { profile_id: String },
    /// Enable, disable, or toggle a shader effect (`on`, `off`, `toggle`)
    Effect {
        effect_id: String,
        #[arg(value_enum)]
        mode: CliEffectMode,
    },
    /// Enable, disable, or toggle Smart Auto-Framing (`on`, `off`, `toggle`)
    AutoFrame {
        #[arg(value_enum)]
        mode: CliEffectMode,
    },
    /// Release or reconnect the active camera (`release`, `reconnect`)
    Camera {
        #[command(subcommand)]
        action: CameraCtlAction,
    },
}

#[derive(Subcommand)]
pub enum RecordCtlAction {
    Start,
    Stop,
    Pause,
    Resume,
}

#[derive(Subcommand)]
pub enum VcamCtlAction {
    Pause,
    Resume,
}

#[derive(Subcommand)]
pub enum CameraCtlAction {
    Release,
    Reconnect,
}

#[derive(clap::ValueEnum, Clone, Copy)]
pub enum CliEffectMode {
    On,
    Off,
    Toggle,
}

fn init_cli_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .try_init();
}

/// Entry point when invoked directly as `lecam-cli` (or via symlink `lecam-cli -> lecam`).
pub fn run_cli() -> Result<()> {
    init_cli_tracing();
    let cli = Cli::parse();
    run_command(cli.command, cli.synthetic, cli.json)
}

/// Entry point when invoked with an explicit argument iterator (e.g. `lecam --cli ...`).
pub fn run_cli_from<I, T>(args: I) -> Result<()>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    init_cli_tracing();
    let cli = Cli::parse_from(args);
    run_command(cli.command, cli.synthetic, cli.json)
}

/// Executes a parsed headless CLI subcommand without starting any GUI or Wayland/X11 session.
pub fn run_command(command: Commands, synthetic: bool, json: bool) -> Result<()> {
    init_cli_tracing();
    let backend = CompositeCaptureBackend::new(synthetic);

    match command {
        Commands::Devices => cmd_devices(&backend, json),
        Commands::Inspect { device } => cmd_inspect(&backend, device.as_deref(), json),
        Commands::SetControl {
            device,
            control,
            value,
        } => cmd_set_control(&backend, device.as_deref(), &control, value),
        Commands::Snapshot { device, out_dir } => {
            cmd_snapshot(synthetic, device.as_deref(), out_dir)
        }
        Commands::Record {
            device,
            seconds,
            out_dir,
            no_audio,
            denoise,
            noise_threshold,
        } => cmd_record(
            synthetic,
            device.as_deref(),
            seconds,
            out_dir,
            !no_audio,
            denoise,
            noise_threshold,
        ),
        Commands::Vcam {
            device,
            seconds,
            loopback,
            verify_consumer,
        } => cmd_vcam(
            synthetic,
            device.as_deref(),
            seconds,
            loopback,
            verify_consumer,
        ),
        Commands::Bench {
            device,
            seconds,
            cpu_only,
        } => cmd_bench(synthetic, device.as_deref(), seconds, cpu_only),
        Commands::Ctl { socket, action } => cmd_ctl(socket, action, json),
    }
}

fn resolve_device_id(
    backend: &CompositeCaptureBackend,
    requested: Option<&str>,
    synthetic: bool,
) -> Result<DeviceId> {
    if let Some(req) = requested {
        return Ok(DeviceId::new(req));
    }
    let list = backend.enumerate()?;
    if let Some(real) = list.iter().find(|d| !d.is_loopback) {
        return Ok(real.id.clone());
    }
    if let Some(first) = list.first() {
        return Ok(first.id.clone());
    }
    if synthetic {
        return Ok(DeviceId::new(SYNTHETIC_DEVICE_ID));
    }
    bail!("No camera devices found (pass --synthetic to use test pattern generator)")
}

fn cmd_devices(backend: &CompositeCaptureBackend, json: bool) -> Result<()> {
    let devices = backend.enumerate()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&devices)?);
        return Ok(());
    }
    if devices.is_empty() {
        println!("No capture devices found.");
    } else {
        println!("Capture Devices:");
        for d in &devices {
            let usb = match (d.usb_vendor_id, d.usb_product_id) {
                (Some(v), Some(p)) => format!(" [{v:04x}:{p:04x}]"),
                _ => String::new(),
            };
            println!(
                "  • {} ({}) — id: {} | driver: {} {}{}",
                d.name, d.path, d.id, d.driver, d.driver_version, usb
            );
        }
    }
    let loopbacks = discover_v4l2loopback_devices();
    let lb_status = check_v4l2loopback_module();
    if !loopbacks.is_empty() {
        println!("\nv4l2loopback Output Nodes:");
        for lb in loopbacks {
            println!("  • {}", lb.label);
        }
    } else if !lb_status.installed {
        println!(
            "\nv4l2loopback: module not installed for kernel {} (hint: {})",
            lb_status.kernel_release, lb_status.install_hint_cmd
        );
    }
    let mics = enumerate_audio_sources();
    if !mics.is_empty() {
        println!("\nMicrophone Sources:");
        for m in mics {
            println!(
                "  • {}{} (id: {})",
                m.name,
                if m.is_default { " [default]" } else { "" },
                m.id
            );
        }
    }
    Ok(())
}

fn cmd_inspect(
    backend: &CompositeCaptureBackend,
    requested: Option<&str>,
    json: bool,
) -> Result<()> {
    let id = resolve_device_id(backend, requested, false)?;
    let mut dev = backend.open(&id)?;
    let info = dev.info().clone();
    let formats = dev.formats()?;
    let mut controls = dev.controls()?;
    let sw = ControlDesc::synthesize_software_fallbacks(&controls);
    controls.extend(sw);

    if json {
        let payload = serde_json::json!({
            "device": info,
            "preferred_format": choose_preferred_format(&formats),
            "formats": formats,
            "controls": controls,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    println!("Device:  {} ({})", info.name, info.path);
    println!("ID:      {}", info.id);
    println!(
        "Driver:  {} v{} ({})",
        info.driver, info.driver_version, info.bus_info
    );
    if let Some(media) = &info.media_node {
        println!("Media:   {media}");
    }
    println!("Caps:    {}", info.capabilities.join(", "));

    println!("\nSupported Formats:");
    for f in &formats {
        println!("  [{}] {}", f.fourcc, f.description);
        for s in &f.sizes {
            let fps_list: Vec<String> = s.intervals.iter().map(|i| i.fps_label()).collect();
            println!(
                "    {:>4}×{:<4}  {}",
                s.width,
                s.height,
                fps_list.join(", ")
            );
        }
    }

    println!("\nControls:");
    for c in &controls {
        let badge = if c.is_software { " [SW]" } else { "" };
        let ro = if !c.flags.is_writable() {
            " (inactive/ro)"
        } else {
            ""
        };
        println!(
            "  [{:<18}] {:<30} = {} (default {}){}{}",
            c.group.label(),
            format!("{} ({})", c.name, c.slug),
            c.value,
            c.default,
            badge,
            ro
        );
    }
    Ok(())
}

fn cmd_set_control(
    backend: &CompositeCaptureBackend,
    requested: Option<&str>,
    control: &str,
    value: i64,
) -> Result<()> {
    let id = resolve_device_id(backend, requested, false)?;
    let mut dev = backend.open(&id)?;
    let controls = dev.controls()?;

    let parsed_id = control
        .strip_prefix("0x")
        .and_then(|h| u32::from_str_radix(h, 16).ok())
        .or_else(|| control.parse::<u32>().ok());

    let desc = controls
        .iter()
        .find(|c| {
            Some(c.id) == parsed_id || c.slug == control || c.name.eq_ignore_ascii_case(control)
        })
        .with_context(|| format!("control '{control}' not found on {id}"))?;

    let applied = dev.set_control(desc.id, value)?;
    println!("{} ({}) -> {applied}", desc.name, desc.slug);
    Ok(())
}

fn cmd_snapshot(synthetic: bool, device: Option<&str>, out_dir: Option<PathBuf>) -> Result<()> {
    let backend = CompositeCaptureBackend::new(synthetic);
    let dev_id = resolve_device_id(&backend, device, synthetic)?;

    let mut engine = EngineHandle::spawn(EngineOptions {
        include_synthetic_camera: synthetic,
        config_store: None,
        initial_gpu: Some(GpuInit::Owned),
        auto_open_first_device: false,
        persist_settings: false,
        ..Default::default()
    })?;
    engine.send(Command::OpenDevice(dev_id));

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut requested_snap = false;
    while Instant::now() < deadline {
        match engine.events().recv_timeout(Duration::from_millis(250)) {
            Ok(Event::Opened(_)) if !requested_snap => {
                requested_snap = true;
                // Wait briefly for camera auto-exposure warm-up frame
                std::thread::sleep(Duration::from_millis(150));
                engine.send(Command::TakeSnapshot(SnapshotSpec {
                    format: SnapshotFormat::Png,
                    apply_effects: true,
                    delay_secs: 0,
                    burst_count: 1,
                    copy_to_clipboard: false,
                    output_dir: out_dir.clone(),
                }));
            }
            Ok(Event::SnapshotSaved(path)) => {
                println!("{}", path.display());
                engine.shutdown();
                return Ok(());
            }
            Ok(Event::Error(err)) => bail!("{err}"),
            _ => {}
        }
    }
    bail!("Timed out waiting for camera snapshot")
}

fn cmd_record(
    synthetic: bool,
    device: Option<&str>,
    seconds: u64,
    out_dir: Option<PathBuf>,
    include_audio: bool,
    denoise: bool,
    noise_threshold: i32,
) -> Result<()> {
    let backend = CompositeCaptureBackend::new(synthetic);
    let dev_id = resolve_device_id(&backend, device, synthetic)?;

    let mut engine = EngineHandle::spawn(EngineOptions {
        include_synthetic_camera: synthetic,
        config_store: None,
        initial_gpu: Some(GpuInit::Owned),
        auto_open_first_device: false,
        persist_settings: false,
        ..Default::default()
    })?;
    engine.send(Command::OpenDevice(dev_id));

    let clip_dur = Duration::from_secs(seconds.clamp(1, 3600));
    let hard_deadline = Instant::now() + clip_dur + Duration::from_secs(10);
    let mut rec_started_at: Option<Instant> = None;
    let mut stop_sent = false;

    while Instant::now() < hard_deadline {
        if let Some(t0) = rec_started_at
            && !stop_sent
            && t0.elapsed() >= clip_dur
        {
            stop_sent = true;
            engine.send(Command::StopRecording);
        }

        match engine.events().recv_timeout(Duration::from_millis(100)) {
            Ok(Event::Opened(_)) if rec_started_at.is_none() => {
                std::thread::sleep(Duration::from_millis(120));
                engine.send(Command::StartRecording(RecordSpec {
                    container: ContainerFormat::Mkv,
                    codec: VideoCodecPref::Auto,
                    bitrate_kbps: 6000,
                    include_audio,
                    audio_device: None,
                    noise_filter_enabled: denoise,
                    noise_threshold_db: noise_threshold,
                    noise_highpass_hz: 85,
                    noise_reduction_ratio: 6,
                    vocal_compressor_enabled: false,
                    limiter_enabled: denoise,
                    output_dir: out_dir.clone(),
                    filename_prefix: "lecam_clip".to_owned(),
                }));
                rec_started_at = Some(Instant::now());
            }
            Ok(Event::RecordingFinished(path)) => {
                println!("{}", path.display());
                engine.shutdown();
                return Ok(());
            }
            Ok(Event::Error(err)) => {
                engine.shutdown();
                bail!("{err}");
            }
            _ => {}
        }
    }
    engine.shutdown();
    bail!("Timed out waiting for recording completion")
}

fn cmd_vcam(
    synthetic: bool,
    device: Option<&str>,
    seconds: u64,
    enable_loopback: bool,
    verify_consumer: bool,
) -> Result<()> {
    let backend = CompositeCaptureBackend::new(synthetic);
    let dev_id = resolve_device_id(&backend, device, synthetic)?;

    let mut engine = EngineHandle::spawn(EngineOptions {
        include_synthetic_camera: synthetic,
        config_store: None,
        initial_gpu: Some(GpuInit::Owned),
        auto_open_first_device: false,
        persist_settings: false,
        ..Default::default()
    })?;
    engine.send(Command::OpenDevice(dev_id));

    let run_dur = Duration::from_secs(seconds.clamp(1, 3600));
    let hard_deadline = Instant::now() + run_dur + Duration::from_secs(8);
    let mut started_at: Option<Instant> = None;

    while Instant::now() < hard_deadline {
        if let Some(t0) = started_at
            && t0.elapsed() >= run_dur
        {
            break;
        }
        match engine.events().recv_timeout(Duration::from_millis(200)) {
            Ok(Event::Opened(_)) if started_at.is_none() => {
                engine.send(Command::SetVirtualCam(VcamSpec {
                    enable_pipewire: true,
                    enable_v4l2loopback: enable_loopback,
                    ..Default::default()
                }));
            }
            Ok(Event::VcamStateChanged(st)) if started_at.is_none() && st.pipewire_active => {
                println!("PipeWire virtual camera live (LeCam Virtual Camera)");
                if verify_consumer {
                    std::thread::sleep(Duration::from_millis(250));
                    if let Ok(dump) = std::process::Command::new("pw-dump").output()
                        && dump.status.success()
                        && let Ok(nodes) = serde_json::from_slice::<serde_json::Value>(&dump.stdout)
                        && let Some(arr) = nodes.as_array()
                        && let Some(node) = arr.iter().find(|n| {
                            n["info"]["props"]["node.name"].as_str() == Some("lecam_virtual_camera")
                        })
                    {
                        let enum_fmts = node["info"]["params"]["EnumFormat"]
                            .as_array()
                            .map_or(0, Vec::len);
                        let role = node["info"]["props"]["media.role"].as_str().unwrap_or("?");
                        let class = node["info"]["props"]["media.class"].as_str().unwrap_or("?");
                        println!(
                            "PipeWire node registered: class={class}, role={role}, EnumFormat entries={enum_fmts}"
                        );
                    }
                    let out = std::process::Command::new("gst-launch-1.0")
                        .args([
                            "-v",
                            "pipewiresrc",
                            "target-object=lecam_virtual_camera",
                            "num-buffers=5",
                            "!",
                            "videoconvert",
                            "!",
                            "fakesink",
                        ])
                        .output()
                        .context("failed spawning gst-launch-1.0 consumer")?;
                    if !out.status.success() {
                        let stderr = String::from_utf8_lossy(&out.stderr);
                        let stdout = String::from_utf8_lossy(&out.stdout);
                        engine.shutdown();
                        bail!("PipeWire consumer test failed:\n{stdout}\n{stderr}");
                    }
                    println!(
                        "Verified: external PipeWire client negotiated SPA_PARAM_Buffers and consumed 5 live frames."
                    );
                    engine.shutdown();
                    return Ok(());
                }
                started_at = Some(Instant::now());
            }
            Ok(Event::Error(err)) => {
                engine.shutdown();
                bail!("{err}");
            }
            _ => {}
        }
    }
    engine.shutdown();
    if started_at.is_none() {
        bail!("PipeWire virtual camera did not start");
    }
    Ok(())
}

fn cmd_bench(synthetic: bool, device: Option<&str>, seconds: u64, cpu_only: bool) -> Result<()> {
    let backend = CompositeCaptureBackend::new(synthetic);
    let dev_id = resolve_device_id(&backend, device, synthetic)?;

    let mut engine = EngineHandle::spawn(EngineOptions {
        include_synthetic_camera: synthetic,
        config_store: None,
        initial_gpu: if cpu_only { None } else { Some(GpuInit::Owned) },
        auto_open_first_device: false,
        persist_settings: false,
        ..Default::default()
    })?;
    engine.send(Command::OpenDevice(dev_id));

    let run_dur = Duration::from_secs(seconds.clamp(1, 300));
    let mut active_fmt = None;
    let mut started_at: Option<Instant> = None;
    let mut last_stats = None;
    let mut samples = 0u32;

    let hard_deadline = Instant::now() + run_dur + Duration::from_secs(5);
    while Instant::now() < hard_deadline {
        if let Some(t0) = started_at
            && t0.elapsed() >= run_dur
        {
            break;
        }
        match engine.events().recv_timeout(Duration::from_millis(250)) {
            Ok(Event::Opened(opened)) => {
                println!(
                    "Benchmarking {} ({}) @ {} [mode: {}] for {}s…",
                    opened.device.name,
                    opened.device.path,
                    opened.active_format,
                    if cpu_only { "CPU" } else { "wgpu" },
                    run_dur.as_secs()
                );
                active_fmt = Some(opened.active_format);
                started_at = Some(Instant::now());
            }
            Ok(Event::Stats(st)) if started_at.is_some() => {
                samples += 1;
                println!(
                    "  [{:>2}s] in: {:>5.1} fps | out: {:>5.1} fps | drop: {} | decode: {:.2} ms | gpu: {:.2} ms | latency: {:.1} ms",
                    samples,
                    st.capture_fps,
                    st.output_fps,
                    st.dropped_frames,
                    st.decode_ms,
                    st.gpu_ms,
                    st.latency_ms
                );
                last_stats = Some(st);
            }
            Ok(Event::Error(e)) => bail!("{e}"),
            _ => {}
        }
    }

    engine.shutdown();
    if active_fmt.is_none() {
        bail!("Failed opening camera for benchmark");
    }
    if let Some(st) = last_stats {
        println!(
            "Done — final throughput {:.1} fps ({} drops).",
            st.output_fps, st.dropped_frames
        );
    }
    Ok(())
}

fn cmd_ctl(socket: Option<PathBuf>, action: CtlCommand, json: bool) -> Result<()> {
    let sock_path = socket.unwrap_or_else(default_ipc_socket_path);
    let req = match action {
        CtlCommand::Status => IpcRequest::Status,
        CtlCommand::Snapshot => IpcRequest::Snapshot,
        CtlCommand::ToggleRecord => IpcRequest::ToggleRecord,
        CtlCommand::Record { action } => match action {
            RecordCtlAction::Start => IpcRequest::RecordStart,
            RecordCtlAction::Stop => IpcRequest::RecordStop,
            RecordCtlAction::Pause => IpcRequest::RecordPause { paused: true },
            RecordCtlAction::Resume => IpcRequest::RecordPause { paused: false },
        },
        CtlCommand::ToggleVcam => IpcRequest::ToggleVcam,
        CtlCommand::Vcam { action } => match action {
            VcamCtlAction::Pause => IpcRequest::VcamPause { paused: true },
            VcamCtlAction::Resume => IpcRequest::VcamPause { paused: false },
        },
        CtlCommand::Preset { preset_id } => IpcRequest::ApplyPreset { preset_id },
        CtlCommand::Profile { profile_id } => {
            let trimmed = profile_id.trim();
            let opt = if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("none")
                || trimmed.eq_ignore_ascii_case("off")
            {
                None
            } else {
                Some(trimmed.to_owned())
            };
            IpcRequest::ActivateProfile { profile_id: opt }
        }
        CtlCommand::Effect { effect_id, mode } => IpcRequest::EffectState {
            effect_id,
            mode: match mode {
                CliEffectMode::On => EffectToggleMode::On,
                CliEffectMode::Off => EffectToggleMode::Off,
                CliEffectMode::Toggle => EffectToggleMode::Toggle,
            },
        },
        CtlCommand::AutoFrame { mode } => IpcRequest::AutoFrame {
            mode: match mode {
                CliEffectMode::On => EffectToggleMode::On,
                CliEffectMode::Off => EffectToggleMode::Off,
                CliEffectMode::Toggle => EffectToggleMode::Toggle,
            },
        },
        CtlCommand::Camera { action } => match action {
            CameraCtlAction::Release => IpcRequest::CameraRelease,
            CameraCtlAction::Reconnect => IpcRequest::CameraReconnect,
        },
    };

    let resp = send_ipc_request(&sock_path, &req)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
        if !resp.ok {
            bail!(
                "{}",
                resp.message
                    .unwrap_or_else(|| "IPC command failed".to_owned())
            );
        }
        return Ok(());
    }

    if !resp.ok {
        bail!(
            "{}",
            resp.message
                .unwrap_or_else(|| "IPC command failed".to_owned())
        );
    }

    if let Some(st) = resp.status {
        println!(
            "Camera:    {}",
            if st.camera_connected {
                format!(
                    "{} ({})",
                    st.device_name.as_deref().unwrap_or("Active"),
                    st.active_format.as_deref().unwrap_or("?")
                )
            } else {
                "Disconnected / Released".to_owned()
            }
        );
        println!(
            "Pipeline:  {:.1} fps | latency {:.1} ms | GPU {:.1} ms",
            st.output_fps, st.latency_ms, st.gpu_ms
        );
        println!(
            "Recording: {}",
            if st.recording_active {
                let s = st.recording_elapsed_ms / 1000;
                format!(
                    "{} {:02}:{:02}",
                    if st.recording_paused {
                        "Paused"
                    } else {
                        "Active"
                    },
                    s / 60,
                    s % 60
                )
            } else {
                "Idle".to_owned()
            }
        );
        println!(
            "Virtual:   PipeWire={} | Loopback={} | Paused={}",
            if st.vcam_pipewire_active {
                "Live"
            } else {
                "Off"
            },
            st.vcam_loopback_active.as_deref().unwrap_or("Off"),
            st.vcam_paused
        );
        if let Some(pr) = &st.active_preset {
            println!("Preset:    {pr}");
        }
        if let Some(prof) = &st.active_profile {
            println!("Profile:   {prof}");
        }
        if !st.effects.is_empty() {
            let list: Vec<String> = st
                .effects
                .iter()
                .map(|e| format!("{} [{}]", e.id, if e.enabled { "on" } else { "off" }))
                .collect();
            println!("Effects:   {}", list.join(", "));
        }
    } else if let Some(msg) = resp.message {
        println!("{msg}");
    }
    Ok(())
}
