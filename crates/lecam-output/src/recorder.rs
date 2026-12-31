#[cfg(all(target_os = "linux", feature = "gstreamer"))]
use std::{fs, thread};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

#[cfg(all(target_os = "linux", feature = "gstreamer"))]
use anyhow::Context;
use anyhow::Result;
#[cfg(any(
    all(target_os = "linux", feature = "gstreamer"),
    not(any(target_os = "windows", target_os = "macos"))
))]
use anyhow::bail;
use crossbeam_channel::Sender;
#[cfg(all(target_os = "linux", feature = "gstreamer"))]
use crossbeam_channel::bounded;
use lecam_core::{AudioSourceInfo, ContainerFormat, RecordSpec, RecordingState, VideoCodecPref};

use crate::dsp::SharedNoiseFilterParams;
#[cfg(all(target_os = "linux", feature = "gstreamer"))]
use crate::{dsp::AudioNoiseGate, snapshot::local_timestamp_slug};

pub struct VideoRecordFrame {
    pub nv12: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub capture_ts: Duration,
}

#[derive(Clone, Debug)]
pub struct ProbedEncoder {
    pub factory_name: &'static str,
    pub pipeline_fragment: String,
    pub is_hardware: bool,
}

#[derive(Clone, Debug)]
pub struct ProbedAudioEncoder {
    pub factory_name: &'static str,
    pub label: &'static str,
    pub pipeline_fragment: String,
}

#[cfg(all(target_os = "linux", feature = "gstreamer"))]
fn encoder_pipeline_fragment(factory_name: &'static str, bitrate_kbps: u32) -> String {
    let kbps = bitrate_kbps.clamp(500, 80_000);
    let bps = u64::from(kbps) * 1000;
    match factory_name {
        "vah264enc" | "vah265enc" | "vaav1enc" | "vaapih264enc" => {
            format!("{factory_name} bitrate={kbps}")
        }
        "nvh264enc" | "nvh265enc" => {
            format!("{factory_name} bitrate={kbps} preset=low-latency-hq")
        }
        "x264enc" => {
            format!("x264enc bitrate={kbps} speed-preset=veryfast tune=zerolatency key-int-max=60")
        }
        "openh264enc" => format!("openh264enc bitrate={bps}"),
        "svtav1enc" => format!("svtav1enc target-bitrate={kbps} preset=8"),
        "vp9enc" => format!("vp9enc target-bitrate={bps} deadline=1 cpu-used=4"),
        "vp8enc" => format!("vp8enc target-bitrate={bps} deadline=1"),
        other => other.to_owned(),
    }
}

/// Returns all installed GStreamer video encoders compatible with `container`, ordered by user
/// codec preference and hardware-first priority so `GstRecorder` can fall back smoothly to a
/// software encoder if a hardware driver fails at runtime.
#[cfg(all(target_os = "linux", feature = "gstreamer"))]
pub fn probe_video_encoders(
    container: ContainerFormat,
    pref: VideoCodecPref,
    bitrate_kbps: u32,
) -> Result<Vec<ProbedEncoder>> {
    use gstreamer as gst;
    gst::init().context("failed initializing GStreamer")?;

    let candidates: &[(&'static str, bool, VideoCodecPref)] = match container {
        ContainerFormat::Webm => &[
            ("vaav1enc", true, VideoCodecPref::Av1),
            ("vp9enc", false, VideoCodecPref::Vp9),
            ("svtav1enc", false, VideoCodecPref::Av1),
            ("vp8enc", false, VideoCodecPref::Vp9),
        ],
        ContainerFormat::Mkv | ContainerFormat::Mp4 => &[
            ("vah264enc", true, VideoCodecPref::H264),
            ("vaapih264enc", true, VideoCodecPref::H264),
            ("nvh264enc", true, VideoCodecPref::H264),
            ("vah265enc", true, VideoCodecPref::Hevc),
            ("nvh265enc", true, VideoCodecPref::Hevc),
            ("vaav1enc", true, VideoCodecPref::Av1),
            ("x264enc", false, VideoCodecPref::H264),
            ("openh264enc", false, VideoCodecPref::H264),
            ("svtav1enc", false, VideoCodecPref::Av1),
            ("vp9enc", false, VideoCodecPref::Vp9),
        ],
    };

    let mut ordered = Vec::new();
    // Preferred codec matches first (HW before SW)
    for &(factory_name, is_hardware, codec) in candidates {
        if (pref == VideoCodecPref::Auto || codec == pref)
            && gst::ElementFactory::find(factory_name).is_some()
        {
            ordered.push(ProbedEncoder {
                factory_name,
                pipeline_fragment: encoder_pipeline_fragment(factory_name, bitrate_kbps),
                is_hardware,
            });
        }
    }
    // Remaining container-compatible fallbacks (so broken HW codecs can fall back to SW)
    for &(factory_name, is_hardware, _) in candidates {
        if !ordered.iter().any(|e| e.factory_name == factory_name)
            && gst::ElementFactory::find(factory_name).is_some()
        {
            ordered.push(ProbedEncoder {
                factory_name,
                pipeline_fragment: encoder_pipeline_fragment(factory_name, bitrate_kbps),
                is_hardware,
            });
        }
    }

    if ordered.is_empty() {
        bail!(
            "No compatible GStreamer video encoder found for {}",
            container.label()
        );
    }
    Ok(ordered)
}

#[cfg(target_os = "windows")]
pub fn probe_video_encoders(
    container: ContainerFormat,
    pref: VideoCodecPref,
    bitrate_kbps: u32,
) -> Result<Vec<ProbedEncoder>> {
    crate::recorder_windows::probe_windows_video_encoders(container, pref, bitrate_kbps)
}

#[cfg(target_os = "macos")]
pub fn probe_video_encoders(
    container: ContainerFormat,
    pref: VideoCodecPref,
    bitrate_kbps: u32,
) -> Result<Vec<ProbedEncoder>> {
    crate::recorder_macos::probe_macos_video_encoders(container, pref, bitrate_kbps)
}

#[cfg(not(any(
    all(target_os = "linux", feature = "gstreamer"),
    target_os = "windows",
    target_os = "macos"
)))]
pub fn probe_video_encoders(
    _container: ContainerFormat,
    _pref: VideoCodecPref,
    _bitrate_kbps: u32,
) -> Result<Vec<ProbedEncoder>> {
    bail!("Native video recording support is not enabled on this target")
}

pub fn probe_video_encoder(
    container: ContainerFormat,
    pref: VideoCodecPref,
    bitrate_kbps: u32,
) -> Result<ProbedEncoder> {
    let mut all = probe_video_encoders(container, pref, bitrate_kbps)?;
    Ok(all.remove(0))
}

/// Lists installed GStreamer video and audio encoders for diagnostic reports.
pub fn list_available_encoders() -> (Vec<String>, Vec<String>) {
    #[cfg(all(target_os = "linux", feature = "gstreamer"))]
    {
        use gstreamer as gst;
        if gst::init().is_err() {
            return (Vec::new(), Vec::new());
        }
        let video_names = [
            "vah264enc",
            "vaapih264enc",
            "nvh264enc",
            "vah265enc",
            "nvh265enc",
            "vaav1enc",
            "x264enc",
            "openh264enc",
            "svtav1enc",
            "vp9enc",
            "vp8enc",
        ];
        let audio_names = [
            "opusenc",
            "voaacenc",
            "fdkaacenc",
            "avenc_aac",
            "lamemp3enc",
            "flacenc",
            "vorbisenc",
        ];
        let videos = video_names
            .into_iter()
            .filter(|n| gst::ElementFactory::find(n).is_some())
            .map(ToOwned::to_owned)
            .collect();
        let audios = audio_names
            .into_iter()
            .filter(|n| gst::ElementFactory::find(n).is_some())
            .map(ToOwned::to_owned)
            .collect();
        (videos, audios)
    }
    #[cfg(target_os = "windows")]
    {
        crate::recorder_windows::list_windows_encoders()
    }
    #[cfg(target_os = "macos")]
    {
        crate::recorder_macos::list_macos_encoders()
    }
    #[cfg(not(any(
        all(target_os = "linux", feature = "gstreamer"),
        target_os = "windows",
        target_os = "macos"
    )))]
    {
        (Vec::new(), Vec::new())
    }
}

/// Probes an installed GStreamer audio encoder compatible with `container` (Opus, AAC, FLAC, MP3,
/// Vorbis) so microphone audio never drops silently when `opusenc` is absent.
#[cfg(all(target_os = "linux", feature = "gstreamer"))]
pub fn probe_audio_encoder(container: ContainerFormat) -> Result<ProbedAudioEncoder> {
    use gstreamer as gst;
    gst::init().context("failed initializing GStreamer")?;

    let has = |name: &str| gst::ElementFactory::find(name).is_some();

    let candidates: &[(&'static str, &'static str)] = match container {
        ContainerFormat::Webm => &[("opusenc", "Opus"), ("vorbisenc", "Vorbis")],
        ContainerFormat::Mp4 => &[
            ("voaacenc", "AAC"),
            ("fdkaacenc", "AAC"),
            ("avenc_aac", "AAC"),
            ("opusenc", "Opus"),
            ("lamemp3enc", "MP3"),
            ("flacenc", "FLAC"),
        ],
        ContainerFormat::Mkv => &[
            ("opusenc", "Opus"),
            ("voaacenc", "AAC"),
            ("fdkaacenc", "AAC"),
            ("avenc_aac", "AAC"),
            ("lamemp3enc", "MP3"),
            ("flacenc", "FLAC"),
            ("vorbisenc", "Vorbis"),
        ],
    };

    let Some(&(factory_name, label)) = candidates.iter().find(|(name, _)| has(name)) else {
        bail!(
            "No compatible GStreamer audio encoder found for {} (install gst-plugins-base for Opus or switch container to MKV/MP4)",
            container.label()
        );
    };

    let pipeline_fragment = match factory_name {
        "opusenc" => "opusenc bitrate=128000".to_owned(),
        "voaacenc" | "fdkaacenc" | "avenc_aac" => {
            if has("aacparse") {
                format!("{factory_name} bitrate=128000 ! aacparse")
            } else {
                format!("{factory_name} bitrate=128000")
            }
        }
        "flacenc" => {
            if has("flacparse") {
                "flacenc ! flacparse".to_owned()
            } else {
                "flacenc".to_owned()
            }
        }
        "lamemp3enc" => {
            if has("mpegaudioparse") {
                "lamemp3enc target=bitrate bitrate=192 cbr=true ! mpegaudioparse".to_owned()
            } else {
                "lamemp3enc target=bitrate bitrate=192 cbr=true".to_owned()
            }
        }
        other => other.to_owned(),
    };

    Ok(ProbedAudioEncoder {
        factory_name,
        label,
        pipeline_fragment,
    })
}

#[cfg(target_os = "windows")]
pub fn probe_audio_encoder(container: ContainerFormat) -> Result<ProbedAudioEncoder> {
    crate::recorder_windows::probe_windows_audio_encoder(container)
}

#[cfg(target_os = "macos")]
pub fn probe_audio_encoder(container: ContainerFormat) -> Result<ProbedAudioEncoder> {
    crate::recorder_macos::probe_macos_audio_encoder(container)
}

#[cfg(not(any(
    all(target_os = "linux", feature = "gstreamer"),
    target_os = "windows",
    target_os = "macos"
)))]
pub fn probe_audio_encoder(_container: ContainerFormat) -> Result<ProbedAudioEncoder> {
    bail!("Native audio encoding support is not enabled on this target")
}

#[cfg(all(target_os = "linux", feature = "gstreamer"))]
fn linux_audio_daemon_reachable() -> bool {
    if std::env::var_os("PULSE_SERVER").is_some() || std::env::var_os("PIPEWIRE_REMOTE").is_some() {
        return true;
    }
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        let base = std::path::PathBuf::from(runtime_dir);
        if base.join("pipewire-0").exists() || base.join("pulse/native").exists() {
            return true;
        }
    }
    Path::new("/run/pulse/native").exists()
}

pub fn enumerate_audio_sources() -> Vec<AudioSourceInfo> {
    #[cfg(all(target_os = "linux", feature = "gstreamer"))]
    {
        use std::sync::Mutex;

        use gstreamer::prelude::*;

        // On headless systems (e.g. CI containers without PipeWire or PulseAudio), skip
        // GStreamer DeviceMonitor entirely to avoid upstream provider teardown crashes.
        if !linux_audio_daemon_reachable() {
            return Vec::new();
        }

        // Serialize one-shot synchronous probe (`monitor.devices()`) without calling
        // `monitor.start()`/`monitor.stop()`, avoiding Ubuntu GStreamer's `gst_device_provider_stop`
        // double-free race across PipeWire/PulseAudio providers.
        static GST_DEVICE_MONITOR_LOCK: Mutex<()> = Mutex::new(());
        let _guard = GST_DEVICE_MONITOR_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        if gstreamer::init().is_err() {
            return Vec::new();
        }
        let monitor = gstreamer::DeviceMonitor::new();
        let caps = gstreamer::Caps::builder("audio/x-raw").build();
        let _ = monitor.add_filter(Some("Audio/Source"), Some(&caps));
        let devices = monitor.devices();

        let mut list = Vec::new();
        for dev in devices {
            let props = dev.properties();
            if let Some(ref s) = props
                && let Ok(media_class) = s.get::<String>("media.class")
                && media_class != "Audio/Source"
            {
                continue;
            }
            let name = dev.display_name().to_string();
            let is_default = props
                .as_ref()
                .and_then(|s| s.get::<bool>("is-default").ok())
                .unwrap_or(false);
            let id = props
                .as_ref()
                .and_then(|s| {
                    s.get::<String>("node.name")
                        .ok()
                        .or_else(|| s.get::<i32>("object.serial").ok().map(|v| v.to_string()))
                        .or_else(|| s.get::<u64>("object.serial").ok().map(|v| v.to_string()))
                        .or_else(|| s.get::<String>("object.serial").ok())
                })
                .unwrap_or_else(|| name.clone());

            if !list
                .iter()
                .any(|existing: &AudioSourceInfo| existing.id == id)
            {
                list.push(AudioSourceInfo {
                    id,
                    name,
                    is_default,
                });
            }
        }
        list.sort_by(|a, b| {
            b.is_default
                .cmp(&a.is_default)
                .then_with(|| a.name.cmp(&b.name))
        });
        list
    }
    #[cfg(target_os = "windows")]
    {
        crate::recorder_windows::enumerate_wasapi_microphones()
    }
    #[cfg(target_os = "macos")]
    {
        crate::recorder_macos::enumerate_coreaudio_microphones()
    }
    #[cfg(not(any(
        all(target_os = "linux", feature = "gstreamer"),
        target_os = "windows",
        target_os = "macos"
    )))]
    {
        Vec::new()
    }
}

/// Real-time microphone DSP configuration applied in both `MicLevelMonitor` (so the
/// live level meter previews the processed signal) and `GstRecorder` (for recorded video audio).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MicNoiseFilter {
    pub enabled: bool,
    /// Noise gate threshold in dBFS (`-60..=-10`). Audio quieter than this threshold is attenuated.
    pub threshold_db: i32,
    /// High-pass cutoff frequency in Hz (`0` disables; e.g. `85` removes fan hum and desk rumble).
    pub highpass_hz: u32,
    /// Expander attenuation ratio (`2..=20`; e.g. `3` gentle, `6` balanced, `12` strong).
    pub ratio: u32,
    /// Soft-knee vocal dynamics compressor (`-18 dBFS`, `3:1`, `+3 dB` makeup).
    pub compressor_enabled: bool,
    /// `-1 dBFS` brickwall peak limiter to prevent clipping.
    pub limiter_enabled: bool,
}

impl MicNoiseFilter {
    pub const fn any_active(self) -> bool {
        self.enabled || self.compressor_enabled || self.limiter_enabled
    }
}

impl Default for MicNoiseFilter {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold_db: -38,
            highpass_hz: 85,
            ratio: 6,
            compressor_enabled: false,
            limiter_enabled: false,
        }
    }
}

impl From<&RecordSpec> for MicNoiseFilter {
    fn from(spec: &RecordSpec) -> Self {
        Self {
            enabled: spec.noise_filter_enabled,
            threshold_db: spec.noise_threshold_db,
            highpass_hz: spec.noise_highpass_hz,
            ratio: spec.noise_reduction_ratio,
            compressor_enabled: spec.vocal_compressor_enabled,
            limiter_enabled: spec.limiter_enabled,
        }
    }
}

/// Attaches our smooth envelope-following Butterworth HPF + hysteresis noise gate (`AudioNoiseGate`)
/// to an `identity` element operating on `audio/x-raw,format=F32LE,rate=48000,channels=2`.
#[cfg(all(target_os = "linux", feature = "gstreamer"))]
fn attach_noise_gate_probe(
    pipeline: &gstreamer::Pipeline,
    element_name: &str,
    params: Arc<SharedNoiseFilterParams>,
) {
    use gstreamer as gst;
    use gstreamer::prelude::*;

    let Some(elem) = pipeline.by_name(element_name) else {
        return;
    };
    let Some(pad) = elem.static_pad("src") else {
        return;
    };

    let state = parking_lot::Mutex::new((AudioNoiseGate::new(48_000), Vec::<f32>::new()));
    pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        let cfg = params.snapshot();
        if !cfg.any_active() {
            let mut guard = state.lock();
            guard.0.process_interleaved(&mut [], 2, cfg);
            return gst::PadProbeReturn::Ok;
        }
        if let Some(gst::PadProbeData::Buffer(ref mut buf)) = info.data {
            let buf_mut = buf.make_mut();
            if let Ok(mut map) = buf_mut.map_writable() {
                let bytes = map.as_mut_slice();
                let sample_count = bytes.len() / 4;
                if sample_count >= 2 {
                    let mut guard = state.lock();
                    let (gate, scratch) = &mut *guard;
                    scratch.clear();
                    scratch.reserve(sample_count);
                    for &chunk in bytes.as_chunks::<4>().0 {
                        scratch.push(f32::from_le_bytes(chunk));
                    }
                    gate.process_interleaved(scratch, 2, cfg);
                    for (chunk, &val) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(scratch.iter())
                    {
                        *chunk = val.to_le_bytes();
                    }
                }
            }
        }
        gst::PadProbeReturn::Ok
    });
}

/// Standalone PipeWire microphone level monitor (`-60.0 .. 0.0` dBFS) so the UI meter stays live
/// even while not actively recording to disk.
pub struct MicLevelMonitor {
    level_centi_db: Arc<AtomicI32>,
    filter_params: Arc<SharedNoiseFilterParams>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl MicLevelMonitor {
    pub fn start(audio_device: Option<String>, noise_filter: MicNoiseFilter) -> Option<Self> {
        #[cfg(all(target_os = "linux", feature = "gstreamer"))]
        {
            use gstreamer as gst;
            use gstreamer::prelude::*;

            if gst::init().is_err() || gst::ElementFactory::find("level").is_none() {
                return None;
            }
            let src_frag = build_audio_src_fragment(audio_device.as_deref())?;
            let desc = format!(
                "{src_frag} ! audio/x-raw ! audioconvert ! audioresample ! audio/x-raw,format=F32LE,rate=48000,channels=2 ! identity name=mon_gate ! level name=lvl interval=80000000 post-messages=true ! fakesink sync=false"
            );
            let pipeline = gst::parse::launch(&desc)
                .ok()?
                .downcast::<gst::Pipeline>()
                .ok()?;

            let filter_params = SharedNoiseFilterParams::new(noise_filter);
            attach_noise_gate_probe(&pipeline, "mon_gate", Arc::clone(&filter_params));

            if pipeline.set_state(gst::State::Playing).is_err() {
                return None;
            }

            let level_centi_db = Arc::new(AtomicI32::new(-6000));
            let level_bg = Arc::clone(&level_centi_db);
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);

            let join = thread::Builder::new()
                .name("lecam-mic-meter".to_owned())
                .spawn(move || {
                    if let Some(bus) = pipeline.bus() {
                        while !stop_bg.load(Ordering::Relaxed) {
                            if let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(80))
                                && let Some(db) = extract_level_rms_db(&msg)
                            {
                                level_bg.store((db * 100.0) as i32, Ordering::Relaxed);
                            }
                        }
                    }
                    let _ = pipeline.set_state(gst::State::Null);
                })
                .ok()?;

            Some(Self {
                level_centi_db,
                filter_params,
                stop,
                join: Some(join),
            })
        }
        #[cfg(target_os = "windows")]
        {
            let level_centi_db = Arc::new(AtomicI32::new(-6000));
            let filter_params = SharedNoiseFilterParams::new(noise_filter);
            let stop = Arc::new(AtomicBool::new(false));
            let join = crate::recorder_windows::start_wasapi_level_monitor(
                audio_device,
                Arc::clone(&filter_params),
                Arc::clone(&level_centi_db),
                Arc::clone(&stop),
            )?;
            Some(Self {
                level_centi_db,
                filter_params,
                stop,
                join: Some(join),
            })
        }
        #[cfg(target_os = "macos")]
        {
            let level_centi_db = Arc::new(AtomicI32::new(-6000));
            let filter_params = SharedNoiseFilterParams::new(noise_filter);
            let stop = Arc::new(AtomicBool::new(false));
            let join = crate::recorder_macos::start_coreaudio_level_monitor(
                audio_device,
                Arc::clone(&filter_params),
                Arc::clone(&level_centi_db),
                Arc::clone(&stop),
            )?;
            Some(Self {
                level_centi_db,
                filter_params,
                stop,
                join: Some(join),
            })
        }
        #[cfg(not(any(
            all(target_os = "linux", feature = "gstreamer"),
            target_os = "windows",
            target_os = "macos"
        )))]
        {
            let _ = (audio_device, noise_filter);
            None
        }
    }

    pub fn update_filter(&self, filter: MicNoiseFilter) {
        self.filter_params.update(filter);
    }

    pub fn level_db(&self) -> f32 {
        (self.level_centi_db.load(Ordering::Relaxed) as f32 / 100.0).clamp(-60.0, 0.0)
    }
}

impl Drop for MicLevelMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

#[cfg(all(target_os = "linux", feature = "gstreamer"))]
fn build_audio_src_fragment(audio_device: Option<&str>) -> Option<String> {
    use gstreamer as gst;

    let resolved_target = audio_device
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            // Pick the active default Audio/Source node so PipeWire never stalls waiting on an
            // offline Bluetooth headset configured in historical WirePlumber settings.
            let sources = enumerate_audio_sources();
            sources
                .iter()
                .find(|s| s.is_default)
                .or_else(|| sources.first())
                .map(|s| s.id.clone())
        });

    // Prefer `pulsesrc` (ranked `primary + 10` in GStreamer because it inherits `GstAudioBaseSrc`
    // with a sample-accurate ringbuffer over `pipewire-pulse`), falling back to `pipewiresrc`.
    if gst::ElementFactory::find("pulsesrc").is_some() {
        if let Some(ref dev) = resolved_target {
            let sanitized: String = dev
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
                .collect();
            if !sanitized.is_empty() && !sanitized.chars().all(|c| c.is_ascii_digit()) {
                return Some(format!("pulsesrc device=\"{sanitized}\""));
            }
        } else {
            return Some("pulsesrc".to_owned());
        }
    }
    if gst::ElementFactory::find("pipewiresrc").is_some() {
        let stream_props = "stream-properties=\"props,media.type=Audio,media.category=Capture\"";
        if let Some(dev) = resolved_target {
            let sanitized: String = dev
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
                .collect();
            if !sanitized.is_empty() {
                return Some(format!(
                    "pipewiresrc target-object=\"{sanitized}\" {stream_props}"
                ));
            }
        }
        return Some(format!("pipewiresrc {stream_props}"));
    }
    if gst::ElementFactory::find("autoaudiosrc").is_some() {
        return Some("autoaudiosrc".to_owned());
    }
    None
}

#[cfg(all(target_os = "linux", feature = "gstreamer"))]
fn extract_level_rms_db(msg: &gstreamer::Message) -> Option<f32> {
    use gstreamer::MessageView;
    let MessageView::Element(elem) = msg.view() else {
        return None;
    };
    let s = elem.structure()?;
    if s.name() != "level" {
        return None;
    }
    let arr = s.get::<gstreamer::glib::ValueArray>("rms").ok()?;
    let mut peak_db = -60.0f32;
    for val in arr.iter() {
        if let Ok(db) = val.get::<f64>()
            && db.is_finite()
        {
            peak_db = peak_db.max((db as f32).clamp(-60.0, 0.0));
        }
    }
    Some(peak_db)
}

#[cfg_attr(
    not(any(
        all(target_os = "linux", feature = "gstreamer"),
        target_os = "windows",
        target_os = "macos"
    )),
    allow(dead_code)
)]
pub(crate) enum RecorderControlMsg {
    Frame(VideoRecordFrame),
    SetPaused(bool),
    Stop,
}

pub struct GstRecorder {
    path: PathBuf,
    width: u32,
    height: u32,
    encoder_name: String,
    fallback_notice: Option<String>,
    started_at: Instant,
    paused_accum_ms: u64,
    pause_started: Option<Instant>,
    paused: Arc<AtomicBool>,
    frames_written: Arc<AtomicU64>,
    frames_dropped: Arc<AtomicU64>,
    mic_level_centi_db: Arc<AtomicI32>,
    tx: Option<Sender<RecorderControlMsg>>,
    worker: Option<JoinHandle<()>>,
}

impl GstRecorder {
    #[cfg(all(target_os = "linux", feature = "gstreamer"))]
    pub fn start(
        spec: &RecordSpec,
        width: u32,
        height: u32,
        fps: u32,
        output_dir: &Path,
    ) -> Result<Self> {
        use gstreamer as gst;
        use gstreamer::prelude::*;

        gst::init().context("failed initializing GStreamer")?;
        let width = width & !1;
        let height = height & !1;
        let fps = fps.clamp(1, 240);
        if width < 16 || height < 16 {
            bail!("recording dimensions {width}x{height} too small");
        }

        fs::create_dir_all(output_dir)
            .with_context(|| format!("failed creating video dir {}", output_dir.display()))?;

        let video_candidates = probe_video_encoders(spec.container, spec.codec, spec.bitrate_kbps)?;
        let probed_audio = if spec.include_audio {
            Some(probe_audio_encoder(spec.container)?)
        } else {
            None
        };

        let prefix = if spec.filename_prefix.trim().is_empty() {
            "lecam"
        } else {
            spec.filename_prefix.trim()
        };
        let path = output_dir.join(format!(
            "{prefix}_{}.{}",
            local_timestamp_slug(),
            spec.container.extension()
        ));

        let mux_frag = match spec.container {
            ContainerFormat::Mkv => "matroskamux name=mux writing-app=LeCam",
            ContainerFormat::Mp4 => "mp4mux name=mux fragment-duration=1000",
            ContainerFormat::Webm => "webmmux name=mux",
        };

        let noise_filter = MicNoiseFilter::from(spec);
        let audio_branch = if let Some(aud) = &probed_audio {
            let audio_src = build_audio_src_fragment(spec.audio_device.as_deref())
                .context("No PipeWire or PulseAudio microphone source plugin found")?;
            let rate_stage = if gst::ElementFactory::find("audiorate").is_some() {
                " ! audiorate"
            } else {
                ""
            };
            format!(
                " {audio_src} ! audio/x-raw ! queue max-size-time=3000000000 max-size-buffers=0 max-size-bytes=0 ! audioconvert ! audioresample{rate_stage} ! audio/x-raw,format=F32LE,rate=48000,channels=2 ! identity name=rec_gate ! level name=reclvl interval=80000000 post-messages=true ! audioconvert ! {} ! queue max-size-time=3000000000 max-size-buffers=0 max-size-bytes=0 ! mux.",
                aud.pipeline_fragment
            )
        } else {
            String::new()
        };

        let escaped_path = path
            .to_str()
            .context("non-UTF8 recording output path")?
            .replace('\\', "\\\\")
            .replace('"', "\\\"");

        let caps = gst::Caps::builder("video/x-raw")
            .field("format", "NV12")
            .field("width", width as i32)
            .field("height", height as i32)
            .field("framerate", gst::Fraction::new(fps as i32, 1))
            .build();

        let primary_encoder = video_candidates[0].clone();
        let mut started: Option<(gst::Pipeline, gstreamer_app::AppSrc, ProbedEncoder)> = None;
        let mut last_err: Option<anyhow::Error> = None;

        for candidate in &video_candidates {
            let parse_tag = match candidate.factory_name {
                s if s.contains("264") => " ! h264parse",
                s if s.contains("265") => " ! h265parse",
                _ => "",
            };
            // Both appsrc (`do-timestamp=true`) and audio source share the live GstPipeline running_time.
            let pipeline_str = format!(
                "appsrc name=vidsrc is-live=true format=time do-timestamp=true ! videoconvert ! {} {parse_tag} ! queue ! {mux_frag} ! filesink location=\"{escaped_path}\"{audio_branch}",
                candidate.pipeline_fragment
            );

            let launch_res: Result<(gst::Pipeline, gstreamer_app::AppSrc)> = (|| {
                let pipeline = gst::parse::launch(&pipeline_str)
                    .with_context(|| format!("failed building GStreamer pipeline: {pipeline_str}"))?
                    .downcast::<gst::Pipeline>()
                    .map_err(|_| anyhow::anyhow!("parsed GStreamer graph was not a Pipeline"))?;

                if probed_audio.is_some() {
                    attach_noise_gate_probe(
                        &pipeline,
                        "rec_gate",
                        SharedNoiseFilterParams::new(noise_filter),
                    );
                }

                let appsrc = pipeline
                    .by_name("vidsrc")
                    .context("missing appsrc 'vidsrc'")?
                    .dynamic_cast::<gstreamer_app::AppSrc>()
                    .map_err(|_| anyhow::anyhow!("vidsrc is not an AppSrc"))?;
                appsrc.set_caps(Some(&caps));
                appsrc.set_format(gst::Format::Time);
                appsrc.set_is_live(true);
                appsrc.set_do_timestamp(true);
                appsrc.set_max_bytes(u64::from(width) * u64::from(height) * 12);

                if let Err(err) = pipeline.set_state(gst::State::Playing) {
                    let _ = pipeline.set_state(gst::State::Null);
                    bail!(
                        "{} failed entering Playing state: {err}",
                        candidate.factory_name
                    );
                }

                // Verify the encoder actually completes live transition without driver init errors.
                let (state_res, _, _) = pipeline.state(Some(gst::ClockTime::from_mseconds(250)));
                let bus_err = pipeline.bus().and_then(|bus| {
                    bus.pop_filtered(&[gst::MessageType::Error])
                        .and_then(|msg| {
                            if let gst::MessageView::Error(e) = msg.view() {
                                Some(format!("{} ({:?})", e.error(), e.debug()))
                            } else {
                                None
                            }
                        })
                });
                if let Some(err_text) = bus_err {
                    let _ = pipeline.set_state(gst::State::Null);
                    bail!(
                        "{} emitted startup error: {err_text}",
                        candidate.factory_name
                    );
                }
                if let Err(err) = state_res {
                    let _ = pipeline.set_state(gst::State::Null);
                    bail!("{} state transition failed: {err}", candidate.factory_name);
                }

                Ok((pipeline, appsrc))
            })();

            match launch_res {
                Ok((pipeline, appsrc)) => {
                    started = Some((pipeline, appsrc, candidate.clone()));
                    break;
                }
                Err(err) => {
                    tracing::warn!(
                        encoder = candidate.factory_name,
                        hardware = candidate.is_hardware,
                        "Video encoder startup failed; trying next fallback: {err}"
                    );
                    let _ = fs::remove_file(&path);
                    last_err = Some(err);
                }
            }
        }

        let (pipeline, appsrc, active_video) = match started {
            Some(v) => v,
            None => {
                return Err(last_err.unwrap_or_else(|| {
                    anyhow::anyhow!("All GStreamer video encoders failed to initialize")
                }));
            }
        };

        let fallback_notice = if active_video.factory_name != primary_encoder.factory_name {
            let mode = if active_video.is_hardware {
                "fallback hardware"
            } else {
                "software"
            };
            Some(format!(
                "Encoder {} unavailable — recording with {mode} {}",
                primary_encoder.factory_name, active_video.factory_name
            ))
        } else {
            None
        };

        let encoder_summary = if let Some(aud) = &probed_audio {
            let filter_tag = if noise_filter.enabled && noise_filter.compressor_enabled {
                " (Denoise + Comp)"
            } else if noise_filter.enabled {
                " (Denoise)"
            } else if noise_filter.compressor_enabled || noise_filter.limiter_enabled {
                " (Dynamics)"
            } else {
                ""
            };
            format!(
                "{} + {}{}",
                active_video.factory_name, aud.label, filter_tag
            )
        } else {
            active_video.factory_name.to_owned()
        };

        let (tx, rx) = bounded::<RecorderControlMsg>(28);
        let paused = Arc::new(AtomicBool::new(false));
        let frames_written = Arc::new(AtomicU64::new(0));
        let frames_dropped = Arc::new(AtomicU64::new(0));
        let mic_level_centi_db = Arc::new(AtomicI32::new(-6000));

        let fw_bg = Arc::clone(&frames_written);
        let mic_bg = Arc::clone(&mic_level_centi_db);
        let mut clock = crate::dsp::RecordingClock::new(fps);

        let worker = thread::Builder::new()
            .name("lecam-gst-recorder".to_owned())
            .spawn(move || {
                let bus = pipeline.bus();

                while let Ok(msg) = rx.recv() {
                    if let Some(bus) = &bus {
                        while let Some(gmsg) = bus.pop() {
                            if let Some(db) = extract_level_rms_db(&gmsg) {
                                mic_bg.store((db * 100.0) as i32, Ordering::Relaxed);
                            }
                        }
                    }

                    match msg {
                        RecorderControlMsg::SetPaused(p) => {
                            clock.set_paused(p, Instant::now());
                            let target = if p {
                                gst::State::Paused
                            } else {
                                gst::State::Playing
                            };
                            let _ = pipeline.set_state(target);
                        }
                        RecorderControlMsg::Stop => break,
                        RecorderControlMsg::Frame(frame) => {
                            if frame.width != width || frame.height != height {
                                continue;
                            }
                            let _ = frame.capture_ts;
                            let (_, actual_dur_ns) =
                                clock.next_video_pts_and_dur_ns(Instant::now());
                            let mut gst_buf = gst::Buffer::from_mut_slice(frame.nv12);
                            if let Some(buf_mut) = gst_buf.get_mut() {
                                buf_mut.set_duration(gst::ClockTime::from_nseconds(actual_dur_ns));
                            }
                            if appsrc.push_buffer(gst_buf).is_ok() {
                                fw_bg.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                }

                // Only wait for EOS finalization if at least one video frame reached the pipeline;
                // waiting on an empty appsrc stalls shutdown and leaves a 0-byte file.
                if fw_bg.load(Ordering::Relaxed) > 0 {
                    let _ = pipeline.set_state(gst::State::Playing);
                    let _ = appsrc.end_of_stream();
                    let _ = pipeline.send_event(gst::event::Eos::new());
                    if let Some(bus) = &bus {
                        let _ = bus.timed_pop_filtered(
                            gst::ClockTime::from_seconds(2),
                            &[gst::MessageType::Eos, gst::MessageType::Error],
                        );
                    }
                }
                let _ = pipeline.set_state(gst::State::Null);
            })?;

        Ok(Self {
            path,
            width,
            height,
            encoder_name: encoder_summary,
            fallback_notice,
            started_at: Instant::now(),
            paused_accum_ms: 0,
            pause_started: None,
            paused,
            frames_written,
            frames_dropped,
            mic_level_centi_db,
            tx: Some(tx),
            worker: Some(worker),
        })
    }

    #[cfg(target_os = "windows")]
    pub fn start(
        spec: &RecordSpec,
        width: u32,
        height: u32,
        fps: u32,
        output_dir: &Path,
    ) -> Result<Self> {
        let paused = Arc::new(AtomicBool::new(false));
        let frames_written = Arc::new(AtomicU64::new(0));
        let frames_dropped = Arc::new(AtomicU64::new(0));
        let mic_level_centi_db = Arc::new(AtomicI32::new(-6000));

        let started = crate::recorder_windows::start_windows_recording(
            spec,
            width,
            height,
            fps,
            output_dir,
            Arc::clone(&paused),
            Arc::clone(&frames_written),
            Arc::clone(&mic_level_centi_db),
        )?;

        Ok(Self {
            path: started.path,
            width: width & !1,
            height: height & !1,
            encoder_name: started.encoder_name,
            fallback_notice: started.fallback_notice,
            started_at: Instant::now(),
            paused_accum_ms: 0,
            pause_started: None,
            paused,
            frames_written,
            frames_dropped,
            mic_level_centi_db,
            tx: Some(started.tx),
            worker: Some(started.worker),
        })
    }

    #[cfg(target_os = "macos")]
    pub fn start(
        spec: &RecordSpec,
        width: u32,
        height: u32,
        fps: u32,
        output_dir: &Path,
    ) -> Result<Self> {
        let paused = Arc::new(AtomicBool::new(false));
        let frames_written = Arc::new(AtomicU64::new(0));
        let frames_dropped = Arc::new(AtomicU64::new(0));
        let mic_level_centi_db = Arc::new(AtomicI32::new(-6000));

        let started = crate::recorder_macos::start_macos_recording(
            spec,
            width,
            height,
            fps,
            output_dir,
            Arc::clone(&paused),
            Arc::clone(&frames_written),
            Arc::clone(&mic_level_centi_db),
        )?;

        Ok(Self {
            path: started.path,
            width: width & !1,
            height: height & !1,
            encoder_name: started.encoder_name,
            fallback_notice: started.fallback_notice,
            started_at: Instant::now(),
            paused_accum_ms: 0,
            pause_started: None,
            paused,
            frames_written,
            frames_dropped,
            mic_level_centi_db,
            tx: Some(started.tx),
            worker: Some(started.worker),
        })
    }

    #[cfg(not(any(
        all(target_os = "linux", feature = "gstreamer"),
        target_os = "windows",
        target_os = "macos"
    )))]
    pub fn start(
        _spec: &RecordSpec,
        _width: u32,
        _height: u32,
        _fps: u32,
        _output_dir: &Path,
    ) -> Result<Self> {
        bail!(
            "Native video recording is not supported on {}",
            std::env::consts::OS
        )
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn frames_written(&self) -> u64 {
        self.frames_written.load(Ordering::Relaxed)
    }

    pub fn submit_frame(&self, frame: VideoRecordFrame) {
        if self.paused.load(Ordering::Relaxed) {
            return;
        }
        if let Some(tx) = &self.tx
            && tx.try_send(RecorderControlMsg::Frame(frame)).is_err()
        {
            self.frames_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn set_paused(&mut self, pause: bool) {
        let was_paused = self.paused.swap(pause, Ordering::Relaxed);
        if pause && !was_paused {
            self.pause_started = Some(Instant::now());
            if let Some(tx) = &self.tx {
                let _ = tx.send(RecorderControlMsg::SetPaused(true));
            }
        } else if !pause && was_paused {
            if let Some(t) = self.pause_started.take() {
                self.paused_accum_ms += t.elapsed().as_millis() as u64;
            }
            if let Some(tx) = &self.tx {
                let _ = tx.send(RecorderControlMsg::SetPaused(false));
            }
        }
    }

    fn current_paused_ms(&self) -> u64 {
        self.paused_accum_ms
            + self
                .pause_started
                .map_or(0, |t| t.elapsed().as_millis() as u64)
    }

    pub fn mic_level_db(&self) -> f32 {
        (self.mic_level_centi_db.load(Ordering::Relaxed) as f32 / 100.0).clamp(-60.0, 0.0)
    }

    pub fn fallback_notice(&self) -> Option<&str> {
        self.fallback_notice.as_deref()
    }

    pub fn state(&self) -> RecordingState {
        let total_ms = self.started_at.elapsed().as_millis() as u64;
        RecordingState::Active {
            path: self.path.clone(),
            elapsed_ms: total_ms.saturating_sub(self.current_paused_ms()),
            frames_written: self.frames_written.load(Ordering::Relaxed),
            frames_dropped: self.frames_dropped.load(Ordering::Relaxed),
            encoder_name: self.encoder_name.clone(),
            paused: self.paused.load(Ordering::Relaxed),
        }
    }

    pub fn stop(mut self) -> PathBuf {
        self.finish_inner();
        self.path.clone()
    }

    fn finish_inner(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(RecorderControlMsg::Stop);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for GstRecorder {
    fn drop(&mut self) {
        self.finish_inner();
    }
}
