//! Native Windows recording & studio microphone pipeline (zero GStreamer / FFmpeg dependencies):
//! - **WASAPI Core Audio** (`IMMDeviceEnumerator`, `IAudioClient`, `IAudioCaptureClient`) for
//!   low-latency microphone enumeration, live dB metering, and recording capture.
//! - **Pure-Rust Studio DSP** (`AudioNoiseGate`: 85 Hz Butterworth HPF + bundled `nnnoiseless`
//!   RNNoise + hysteresis gate + soft-knee vocal compressor + `-1 dBFS` brickwall limiter).
//! - **Windows Media Foundation `IMFSinkWriter`** (`MFCreateSinkWriterFromURL`) with hardware
//!   transform acceleration (`MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS`) for NV12 → H.264 / HEVC +
//!   PCM16 → AAC muxing directly into `.mp4`.

use std::{
    ffi::OsStr,
    fs,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Once,
        atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::{Sender, bounded};
use lecam_core::{AudioSourceInfo, ContainerFormat, RecordSpec, VideoCodecPref};
use windows::{
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        Media::{
            Audio::{
                AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE,
                IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator,
                MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eConsole,
            },
            MediaFoundation::{
                IMFAttributes, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter,
                MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
                MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS,
                MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
                MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO,
                MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
                MF_SINK_WRITER_DISABLE_THROTTLING, MF_VERSION, MFAudioFormat_AAC,
                MFAudioFormat_PCM, MFCreateAttributes, MFCreateMediaType, MFCreateMemoryBuffer,
                MFCreateSample, MFCreateSinkWriterFromURL, MFMediaType_Audio, MFMediaType_Video,
                MFSTARTUP_LITE, MFStartup, MFVideoFormat_H264, MFVideoFormat_HEVC,
                MFVideoFormat_NV12, MFVideoInterlace_Progressive,
            },
        },
        System::Com::{
            CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
            STGM_READ,
        },
    },
    core::{GUID, PCWSTR},
};

use crate::{
    dsp::{
        AudioNoiseGate, SharedNoiseFilterParams, compute_rms_dbfs, resample_to_stereo_48k,
        stereo_f32_to_i16_le_bytes,
    },
    recorder::{MicNoiseFilter, ProbedAudioEncoder, ProbedEncoder, RecorderControlMsg},
    snapshot::local_timestamp_slug,
};

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

static MF_OUT_INIT: Once = Once::new();

fn ensure_mf_out_started() -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut err_msg: Option<String> = None;
    MF_OUT_INIT.call_once(|| {
        if let Err(err) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) } {
            err_msg = Some(format!("MFStartup failed: {err}"));
        }
    });
    if let Some(m) = err_msg {
        bail!("{m}");
    }
    Ok(())
}

fn pack_u64(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

fn widen_os(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

pub fn list_windows_encoders() -> (Vec<String>, Vec<String>) {
    (
        vec!["MF H.264 (HW/SW)".to_owned(), "MF HEVC (HW/SW)".to_owned()],
        vec!["MF AAC (48 kHz)".to_owned()],
    )
}

pub fn probe_windows_video_encoders(
    _container: ContainerFormat,
    pref: VideoCodecPref,
    bitrate_kbps: u32,
) -> Result<Vec<ProbedEncoder>> {
    let kbps = bitrate_kbps.clamp(500, 80_000);
    let h264 = ProbedEncoder {
        factory_name: "mf_h264",
        pipeline_fragment: format!("MF H.264 {kbps} kbps"),
        is_hardware: true,
    };
    let hevc = ProbedEncoder {
        factory_name: "mf_hevc",
        pipeline_fragment: format!("MF HEVC {kbps} kbps"),
        is_hardware: true,
    };
    match pref {
        VideoCodecPref::Hevc => Ok(vec![hevc, h264]),
        _ => Ok(vec![h264, hevc]),
    }
}

pub fn probe_windows_audio_encoder(_container: ContainerFormat) -> Result<ProbedAudioEncoder> {
    Ok(ProbedAudioEncoder {
        factory_name: "mf_aac",
        label: "AAC",
        pipeline_fragment: "MF AAC 160 kbps".to_owned(),
    })
}

/// Enumerates active Windows WASAPI capture (microphone) endpoints.
pub fn enumerate_wasapi_microphones() -> Vec<AudioSourceInfo> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let Ok(enumerator) = (unsafe {
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
    }) else {
        return Vec::new();
    };

    let default_id = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
        .ok()
        .and_then(|dev| read_device_id(&dev));

    let Ok(collection) = (unsafe { enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) })
    else {
        return Vec::new();
    };
    let count = unsafe { collection.GetCount() }.unwrap_or(0);
    let mut out = Vec::with_capacity(count as usize);

    for i in 0..count {
        let Ok(dev) = (unsafe { collection.Item(i) }) else {
            continue;
        };
        let Some(id) = read_device_id(&dev) else {
            continue;
        };
        let name =
            read_device_friendly_name(&dev).unwrap_or_else(|| format!("Microphone {}", i + 1));
        let is_default = default_id.as_deref() == Some(id.as_str());
        out.push(AudioSourceInfo {
            id,
            name,
            is_default,
        });
    }

    out.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

fn read_device_id(dev: &IMMDevice) -> Option<String> {
    let pwstr = unsafe { dev.GetId() }.ok()?;
    let text = unsafe { pwstr.to_string() }.ok();
    unsafe {
        CoTaskMemFree(Some(pwstr.0 as *const _));
    }
    text
}

fn read_device_friendly_name(dev: &IMMDevice) -> Option<String> {
    let store = unsafe { dev.OpenPropertyStore(STGM_READ) }.ok()?;
    let prop = unsafe { store.GetValue(&PKEY_Device_FriendlyName) }.ok()?;
    let s = prop.to_string();
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn open_wasapi_capture_device(device_id: Option<&str>) -> Result<IMMDevice> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .context("Failed creating Windows MMDeviceEnumerator")?;

    if let Some(target_id) = device_id.map(str::trim).filter(|s| !s.is_empty()) {
        let wide = widen_os(OsStr::new(target_id));
        if let Ok(dev) = unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())) } {
            return Ok(dev);
        }
        // Fallback: search by friendly name if caller passed a display name
        if let Ok(col) = unsafe { enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) } {
            let count = unsafe { col.GetCount() }.unwrap_or(0);
            for i in 0..count {
                if let Ok(dev) = unsafe { col.Item(i) }
                    && read_device_friendly_name(&dev).as_deref() == Some(target_id)
                {
                    return Ok(dev);
                }
            }
        }
    }

    unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
        .context("No active Windows default microphone found")
}

#[derive(Clone, Copy, Debug)]
enum WasapiSampleFmt {
    Float32,
    Int16,
}

struct WasapiCaptureSession {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    sample_rate: u32,
    channels: usize,
    sample_fmt: WasapiSampleFmt,
}

impl WasapiCaptureSession {
    fn open(device_id: Option<&str>) -> Result<Self> {
        let dev = open_wasapi_capture_device(device_id)?;
        let client: IAudioClient = unsafe { dev.Activate(CLSCTX_ALL, None) }
            .context("IMMDevice::Activate(IAudioClient) failed")?;
        let mix_ptr =
            unsafe { client.GetMixFormat() }.context("IAudioClient::GetMixFormat failed")?;
        if mix_ptr.is_null() {
            bail!("WASAPI GetMixFormat returned null");
        }

        let wf: WAVEFORMATEX = unsafe { std::ptr::read_unaligned(mix_ptr) };
        let format_tag = wf.wFormatTag;
        let bits_per_sample = wf.wBitsPerSample;
        let sample_rate = wf.nSamplesPerSec.max(8000);
        let channels = (wf.nChannels as usize).max(1);
        let is_float = if format_tag == WAVE_FORMAT_IEEE_FLOAT {
            true
        } else if format_tag == WAVE_FORMAT_EXTENSIBLE {
            let ext = unsafe { std::ptr::read_unaligned(mix_ptr as *const WAVEFORMATEXTENSIBLE) };
            let sub = { ext.SubFormat };
            sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
        } else if format_tag == WAVE_FORMAT_PCM {
            false
        } else {
            bits_per_sample == 32
        };
        let sample_fmt = if is_float && bits_per_sample == 32 {
            WasapiSampleFmt::Float32
        } else if bits_per_sample == 16 {
            WasapiSampleFmt::Int16
        } else {
            unsafe {
                CoTaskMemFree(Some(mix_ptr as *const _));
            }
            bail!(
                "Unsupported WASAPI mix format: tag={} bits={} rate={} ch={}",
                format_tag,
                bits_per_sample,
                sample_rate,
                channels
            );
        };

        // 100 ms shared-mode buffer (in 100-nanosecond units)
        let init_res =
            unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1_000_000, 0, mix_ptr, None) };
        unsafe {
            CoTaskMemFree(Some(mix_ptr as *const _));
        }
        init_res.context("IAudioClient::Initialize failed")?;

        let capture: IAudioCaptureClient = unsafe { client.GetService() }
            .context("IAudioClient::GetService(IAudioCaptureClient) failed")?;
        unsafe { client.Start() }.context("IAudioClient::Start failed")?;

        Ok(Self {
            client,
            capture,
            sample_rate,
            channels,
            sample_fmt,
        })
    }

    /// Reads all currently queued WASAPI packets, converting them to interleaved `f32` at native rate.
    fn drain_f32(&self, out_native_f32: &mut Vec<f32>) -> Result<()> {
        out_native_f32.clear();
        loop {
            let packet_frames = unsafe { self.capture.GetNextPacketSize() }.unwrap_or(0);
            if packet_frames == 0 {
                break;
            }
            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            let mut num_frames = 0u32;
            let mut flags = 0u32;
            if unsafe {
                self.capture
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
            }
            .is_err()
            {
                break;
            }

            let sample_count = (num_frames as usize) * self.channels;
            let silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null();
            if silent {
                out_native_f32.resize(out_native_f32.len() + sample_count, 0.0);
            } else {
                match self.sample_fmt {
                    WasapiSampleFmt::Float32 => {
                        let bytes =
                            unsafe { std::slice::from_raw_parts(data_ptr, sample_count * 4) };
                        out_native_f32.reserve(sample_count);
                        for &chunk in bytes.as_chunks::<4>().0 {
                            out_native_f32.push(f32::from_le_bytes(chunk));
                        }
                    }
                    WasapiSampleFmt::Int16 => {
                        let bytes =
                            unsafe { std::slice::from_raw_parts(data_ptr, sample_count * 2) };
                        out_native_f32.reserve(sample_count);
                        for &chunk in bytes.as_chunks::<2>().0 {
                            let s = i16::from_le_bytes(chunk);
                            out_native_f32.push(f32::from(s) / 32_768.0);
                        }
                    }
                }
            }
            let _ = unsafe { self.capture.ReleaseBuffer(num_frames) };
        }
        Ok(())
    }
}

impl Drop for WasapiCaptureSession {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// Spawns a live WASAPI microphone level monitor using LeCam's pure-Rust RNNoise/HPF/gate DSP.
pub fn start_wasapi_level_monitor(
    audio_device: Option<String>,
    filter_params: Arc<SharedNoiseFilterParams>,
    level_centi_db: Arc<AtomicI32>,
    stop: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    thread::Builder::new()
        .name("lecam-wasapi-meter".to_owned())
        .spawn(move || {
            let Ok(session) = WasapiCaptureSession::open(audio_device.as_deref()) else {
                return;
            };
            let mut gate = AudioNoiseGate::new(48_000);
            let mut raw_f32 = Vec::<f32>::with_capacity(4096);
            let mut stereo_48k = Vec::<f32>::with_capacity(4096);

            while !stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(20));
                if session.drain_f32(&mut raw_f32).is_err() || raw_f32.is_empty() {
                    continue;
                }
                resample_to_stereo_48k(
                    &raw_f32,
                    session.sample_rate,
                    session.channels,
                    &mut stereo_48k,
                );
                if stereo_48k.is_empty() {
                    continue;
                }
                let cfg = filter_params.snapshot();
                gate.process_interleaved(&mut stereo_48k, 2, cfg);
                let db = compute_rms_dbfs(&stereo_48k);
                level_centi_db.store((db * 100.0) as i32, Ordering::Relaxed);
            }
        })
        .ok()
}

pub(crate) struct WindowsRecorderStart {
    pub path: PathBuf,
    pub encoder_name: String,
    pub fallback_notice: Option<String>,
    pub tx: Sender<RecorderControlMsg>,
    pub worker: JoinHandle<()>,
}

/// Starts a native Windows Media Foundation `IMFSinkWriter` H.264/HEVC + WASAPI/RNNoise/AAC
/// `.mp4` recording session.
#[allow(clippy::too_many_arguments)]
pub(crate) fn start_windows_recording(
    spec: &RecordSpec,
    width: u32,
    height: u32,
    fps: u32,
    output_dir: &Path,
    paused: Arc<AtomicBool>,
    frames_written: Arc<AtomicU64>,
    mic_level_centi_db: Arc<AtomicI32>,
) -> Result<WindowsRecorderStart> {
    ensure_mf_out_started()?;
    let width = width & !1;
    let height = height & !1;
    let fps = fps.clamp(1, 240);
    if width < 16 || height < 16 {
        bail!("recording dimensions {width}x{height} too small");
    }

    fs::create_dir_all(output_dir)
        .with_context(|| format!("failed creating video dir {}", output_dir.display()))?;

    let mut fallback_notes: Vec<String> = Vec::new();
    if spec.container != ContainerFormat::Mp4 {
        fallback_notes.push(format!(
            "Windows native Media Foundation writes MP4 (switched from {})",
            spec.container.label()
        ));
    }

    let slug = local_timestamp_slug();
    let prefix = if spec.filename_prefix.trim().is_empty() {
        "lecam"
    } else {
        spec.filename_prefix.trim()
    };
    let path = output_dir.join(format!("{prefix}_{slug}.mp4"));

    // Verify we can open a WASAPI microphone before initializing the audio track in IMFSinkWriter
    let want_audio = spec.include_audio;
    let audio_device = spec.audio_device.clone();
    let noise_filter = MicNoiseFilter::from(spec);
    let audio_available = want_audio && open_wasapi_capture_device(audio_device.as_deref()).is_ok();
    if want_audio && !audio_available {
        fallback_notes.push("No active Windows microphone found; recording video only".to_owned());
    }

    let (tx, rx) = bounded::<RecorderControlMsg>(28);
    let (init_tx, init_rx) = bounded::<Result<(String, Option<String>)>>(1);

    let path_bg = path.clone();
    let codec_pref = spec.codec;
    let bitrate_kbps = spec.bitrate_kbps.clamp(500, 80_000);
    let fw_bg = Arc::clone(&frames_written);
    let paused_bg = Arc::clone(&paused);
    let mic_bg = Arc::clone(&mic_level_centi_db);

    let worker = thread::Builder::new()
        .name("lecam-mf-recorder".to_owned())
        .spawn(move || {
            let setup = init_mf_sink_writer(
                &path_bg,
                width,
                height,
                fps,
                codec_pref,
                bitrate_kbps,
                audio_available,
            );
            let MfSinkSetup {
                writer,
                video_stream,
                audio_stream,
                video_label,
                codec_note,
            } = match setup {
                Ok(v) => v,
                Err(err) => {
                    let _ = init_tx.send(Err(err));
                    return;
                }
            };

            let mut notes = fallback_notes;
            if let Some(note) = codec_note {
                notes.push(note);
            }
            let encoder_summary = if audio_stream.is_some() {
                let filter_tag = if noise_filter.enabled {
                    " (RNNoise)"
                } else if noise_filter.compressor_enabled || noise_filter.limiter_enabled {
                    " (Dynamics)"
                } else {
                    ""
                };
                format!("{video_label} + AAC{filter_tag}")
            } else {
                video_label
            };
            let fallback_notice = (!notes.is_empty()).then(|| notes.join(" · "));
            let _ = init_tx.send(Ok((encoder_summary, fallback_notice)));

            // Optional WASAPI capture worker pushing denoised 48 kHz stereo PCM16 chunks
            // Gated on `video_started` so audio and video anchor cleanly at t = 0 together.
            let audio_stop = Arc::new(AtomicBool::new(false));
            let video_started = Arc::new(AtomicBool::new(false));
            let (audio_tx, audio_rx) = bounded::<Vec<u8>>(48);
            let audio_join = if audio_stream.is_some() {
                let stop_a = Arc::clone(&audio_stop);
                let started_a = Arc::clone(&video_started);
                let paused_a = Arc::clone(&paused_bg);
                let mic_a = Arc::clone(&mic_bg);
                thread::Builder::new()
                    .name("lecam-wasapi-rec".to_owned())
                    .spawn(move || {
                        let Ok(session) = WasapiCaptureSession::open(audio_device.as_deref())
                        else {
                            return;
                        };
                        let mut gate = AudioNoiseGate::new(48_000);
                        let mut raw_f32 = Vec::<f32>::with_capacity(4096);
                        let mut stereo_48k = Vec::<f32>::with_capacity(4096);
                        let mut pcm_bytes = Vec::<u8>::with_capacity(8192);

                        while !stop_a.load(Ordering::Relaxed) {
                            thread::sleep(Duration::from_millis(12));
                            if session.drain_f32(&mut raw_f32).is_err() || raw_f32.is_empty() {
                                continue;
                            }
                            resample_to_stereo_48k(
                                &raw_f32,
                                session.sample_rate,
                                session.channels,
                                &mut stereo_48k,
                            );
                            if stereo_48k.is_empty() {
                                continue;
                            }
                            gate.process_interleaved(&mut stereo_48k, 2, noise_filter);
                            let db = compute_rms_dbfs(&stereo_48k);
                            mic_a.store((db * 100.0) as i32, Ordering::Relaxed);

                            if started_a.load(Ordering::Relaxed)
                                && !paused_a.load(Ordering::Relaxed)
                            {
                                stereo_f32_to_i16_le_bytes(&stereo_48k, &mut pcm_bytes);
                                let _ = audio_tx.try_send(pcm_bytes.clone());
                            }
                        }
                    })
                    .ok()
            } else {
                None
            };

            let mut clock = crate::dsp::RecordingClock::new(fps);
            let mut audio_samples_written = 0u64;
            let mut is_paused = false;

            while let Ok(msg) = rx.recv() {
                // Drain ready denoised audio chunks once the first video frame has anchored t = 0
                if let Some(a_idx) = audio_stream {
                    while let Ok(pcm) = audio_rx.try_recv() {
                        if !clock.is_started() {
                            continue;
                        }
                        let sample_frames = (pcm.len() / 4) as u64; // 2 ch * 2 bytes
                        if sample_frames == 0 {
                            continue;
                        }
                        let ts_100ns =
                            ((audio_samples_written as u128 * 10_000_000) / 48_000) as i64;
                        let dur_100ns = ((sample_frames as u128 * 10_000_000) / 48_000) as i64;
                        if let Ok(sample) = make_mf_sample(&pcm, ts_100ns, dur_100ns) {
                            let _ = unsafe { writer.WriteSample(a_idx, &sample) };
                            audio_samples_written += sample_frames;
                        }
                    }
                }

                match msg {
                    RecorderControlMsg::SetPaused(p) => {
                        is_paused = p;
                        clock.set_paused(p, std::time::Instant::now());
                    }
                    RecorderControlMsg::Stop => break,
                    RecorderControlMsg::Frame(frame) => {
                        if is_paused || frame.width != width || frame.height != height {
                            continue;
                        }
                        let expected_nv12 = (width as usize) * (height as usize) * 3 / 2;
                        if frame.nv12.len() < expected_nv12 {
                            continue;
                        }
                        let (video_ts_100ns, frame_dur_100ns) =
                            clock.next_video_pts_and_dur_100ns(std::time::Instant::now());
                        if let Ok(sample) = make_mf_sample(
                            &frame.nv12[..expected_nv12],
                            video_ts_100ns,
                            frame_dur_100ns,
                        ) && unsafe { writer.WriteSample(video_stream, &sample) }.is_ok()
                        {
                            video_started.store(true, Ordering::Relaxed);
                            fw_bg.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }

            audio_stop.store(true, Ordering::Relaxed);
            if let Some(j) = audio_join {
                let _ = j.join();
            }
            if fw_bg.load(Ordering::Relaxed) > 0 {
                let _ = unsafe { writer.Finalize() };
            }
        })
        .context("failed spawning Windows Media Foundation recorder thread")?;

    let (encoder_name, fallback_notice) = init_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| anyhow!("Timed out initializing Windows Media Foundation recorder"))??;

    Ok(WindowsRecorderStart {
        path,
        encoder_name,
        fallback_notice,
        tx,
        worker,
    })
}

struct MfSinkSetup {
    writer: IMFSinkWriter,
    video_stream: u32,
    audio_stream: Option<u32>,
    video_label: String,
    codec_note: Option<String>,
}

fn init_mf_sink_writer(
    path: &Path,
    width: u32,
    height: u32,
    fps: u32,
    codec_pref: VideoCodecPref,
    bitrate_kbps: u32,
    include_audio: bool,
) -> Result<MfSinkSetup> {
    ensure_mf_out_started()?;
    let url_w = widen_os(path.as_os_str());

    let mut attrs: Option<IMFAttributes> = None;
    unsafe {
        MFCreateAttributes(&mut attrs, 2).context("MFCreateAttributes failed")?;
    }
    let attrs = attrs.ok_or_else(|| anyhow!("MFCreateAttributes returned null"))?;
    unsafe {
        let _ = attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
        let _ = attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1);
    }

    let writer = unsafe { MFCreateSinkWriterFromURL(PCWSTR(url_w.as_ptr()), None, &attrs) }
        .context("MFCreateSinkWriterFromURL failed")?;

    // Try requested video codec (HEVC if explicitly selected), falling back cleanly to H.264.
    let (video_stream, video_label, codec_note) = if codec_pref == VideoCodecPref::Hevc {
        match configure_video_stream(
            &writer,
            MFVideoFormat_HEVC,
            width,
            height,
            fps,
            bitrate_kbps,
        ) {
            Ok(idx) => (idx, "MF HEVC".to_owned(), None),
            Err(err) => {
                tracing::warn!("Windows MF HEVC unavailable ({err}); falling back to H.264");
                let idx = configure_video_stream(
                    &writer,
                    MFVideoFormat_H264,
                    width,
                    height,
                    fps,
                    bitrate_kbps,
                )
                .context("Failed configuring Windows MF H.264 video stream")?;
                (
                    idx,
                    "MF H.264".to_owned(),
                    Some("HEVC encoder unavailable on this PC; fell back to MF H.264".to_owned()),
                )
            }
        }
    } else {
        let idx = configure_video_stream(
            &writer,
            MFVideoFormat_H264,
            width,
            height,
            fps,
            bitrate_kbps,
        )
        .context("Failed configuring Windows MF H.264 video stream")?;
        (idx, "MF H.264".to_owned(), None)
    };

    let audio_stream = if include_audio {
        match configure_aac_audio_stream(&writer) {
            Ok(idx) => Some(idx),
            Err(err) => {
                tracing::warn!("Windows MF AAC audio stream unavailable: {err}");
                None
            }
        }
    } else {
        None
    };

    unsafe { writer.BeginWriting() }.context("IMFSinkWriter::BeginWriting failed")?;

    Ok(MfSinkSetup {
        writer,
        video_stream,
        audio_stream,
        video_label,
        codec_note,
    })
}

fn configure_video_stream(
    writer: &IMFSinkWriter,
    out_subtype: GUID,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
) -> Result<u32> {
    unsafe {
        let out_type: IMFMediaType = MFCreateMediaType()?;
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &out_subtype)?;
        out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps.saturating_mul(1000))?;
        out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))?;
        out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1))?;
        out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))?;

        let stream_idx = writer.AddStream(&out_type)?;

        let in_type: IMFMediaType = MFCreateMediaType()?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))?;
        in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1))?;
        in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))?;

        writer.SetInputMediaType(stream_idx, &in_type, None)?;
        Ok(stream_idx)
    }
}

fn configure_aac_audio_stream(writer: &IMFSinkWriter) -> Result<u32> {
    unsafe {
        let out_type: IMFMediaType = MFCreateMediaType()?;
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        out_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        out_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000)?;
        out_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        out_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 20_000)?; // 160 kbps

        let stream_idx = writer.AddStream(&out_type)?;

        let in_type: IMFMediaType = MFCreateMediaType()?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        in_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        in_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000)?;
        in_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        in_type.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        in_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 48_000 * 4)?;

        writer.SetInputMediaType(stream_idx, &in_type, None)?;
        Ok(stream_idx)
    }
}

fn make_mf_sample(bytes: &[u8], sample_time_100ns: i64, duration_100ns: i64) -> Result<IMFSample> {
    unsafe {
        let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        buffer.Lock(&mut ptr, None, None)?;
        if !ptr.is_null() && !bytes.is_empty() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        }
        buffer.Unlock()?;
        buffer.SetCurrentLength(bytes.len() as u32)?;

        let sample: IMFSample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(sample_time_100ns)?;
        sample.SetSampleDuration(duration_100ns)?;
        Ok(sample)
    }
}
