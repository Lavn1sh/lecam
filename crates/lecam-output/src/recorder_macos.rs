//! Native macOS recording & studio microphone pipeline (zero GStreamer / FFmpeg dependencies):
//! - **CoreAudio** (`AudioObjectGetPropertyData` + `AudioQueueNewInput` in canonical 48 kHz
//!   stereo `Float32`) for microphone enumeration, live dB metering, and recording capture.
//! - **Pure-Rust Studio DSP** (`AudioNoiseGate`: 85 Hz Butterworth HPF + bundled `nnnoiseless`
//!   RNNoise + hysteresis gate + soft-knee vocal compressor + `-1 dBFS` brickwall limiter).
//! - **Apple `AVAssetWriter` / VideoToolbox** hardware H.264 / HEVC + AAC `.mp4` recording.

use std::{
    ffi::{CStr, CString, c_char, c_void},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::{Sender, bounded};
use lecam_core::{AudioSourceInfo, ContainerFormat, RecordSpec, VideoCodecPref};

use crate::{
    dsp::{AudioNoiseGate, SharedNoiseFilterParams, compute_rms_dbfs, stereo_f32_to_i16_le_bytes},
    recorder::{MicNoiseFilter, ProbedAudioEncoder, ProbedEncoder, RecorderControlMsg},
    snapshot::local_timestamp_slug,
};

type LeCamMicInfoCb =
    extern "C" fn(ctx: *mut c_void, uid: *const c_char, name: *const c_char, is_default: i32);
type LeCamAudioF32Cb = extern "C" fn(ctx: *mut c_void, samples: *const f32, sample_count: usize);

unsafe extern "C" {
    fn lecam_macos_enumerate_mics(cb: LeCamMicInfoCb, ctx: *mut c_void);
    fn lecam_macos_mic_start(
        uid: *const c_char,
        cb: LeCamAudioF32Cb,
        ctx: *mut c_void,
    ) -> *mut c_void;
    fn lecam_macos_mic_stop(handle: *mut c_void);
    fn lecam_macos_rec_start(
        path: *const c_char,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        use_hevc: i32,
        include_audio: i32,
        err_buf: *mut c_char,
        err_buf_len: usize,
    ) -> *mut c_void;
    fn lecam_macos_rec_write_nv12(
        handle: *mut c_void,
        nv12: *const u8,
        len: usize,
        pts_us: i64,
    ) -> i32;
    fn lecam_macos_rec_write_pcm16(
        handle: *mut c_void,
        pcm: *const u8,
        len: usize,
        sample_offset: u64,
    ) -> i32;
    fn lecam_macos_rec_finish(handle: *mut c_void);
}

unsafe fn cstr_lossy(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

extern "C" fn on_mic_info(
    ctx: *mut c_void,
    uid: *const c_char,
    name: *const c_char,
    is_default: i32,
) {
    let out = unsafe { &mut *(ctx as *mut Vec<AudioSourceInfo>) };
    let uid_s = unsafe { cstr_lossy(uid) };
    if uid_s.is_empty() {
        return;
    }
    let name_s = unsafe { cstr_lossy(name) };
    out.push(AudioSourceInfo {
        id: uid_s,
        name: if name_s.is_empty() {
            "macOS Microphone".to_owned()
        } else {
            name_s
        },
        is_default: is_default != 0,
    });
}

pub fn enumerate_coreaudio_microphones() -> Vec<AudioSourceInfo> {
    let mut out: Vec<AudioSourceInfo> = Vec::new();
    unsafe {
        lecam_macos_enumerate_mics(on_mic_info, (&raw mut out).cast::<c_void>());
    }
    out.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

pub fn list_macos_encoders() -> (Vec<String>, Vec<String>) {
    (
        vec![
            "VideoToolbox H.264 (HW)".to_owned(),
            "VideoToolbox HEVC (HW)".to_owned(),
        ],
        vec!["CoreAudio AAC (48 kHz)".to_owned()],
    )
}

pub fn probe_macos_video_encoders(
    _container: ContainerFormat,
    pref: VideoCodecPref,
    bitrate_kbps: u32,
) -> Result<Vec<ProbedEncoder>> {
    let kbps = bitrate_kbps.clamp(500, 80_000);
    let h264 = ProbedEncoder {
        factory_name: "vt_h264",
        pipeline_fragment: format!("VideoToolbox H.264 {kbps} kbps"),
        is_hardware: true,
    };
    let hevc = ProbedEncoder {
        factory_name: "vt_hevc",
        pipeline_fragment: format!("VideoToolbox HEVC {kbps} kbps"),
        is_hardware: true,
    };
    match pref {
        VideoCodecPref::Hevc => Ok(vec![hevc, h264]),
        _ => Ok(vec![h264, hevc]),
    }
}

pub fn probe_macos_audio_encoder(_container: ContainerFormat) -> Result<ProbedAudioEncoder> {
    Ok(ProbedAudioEncoder {
        factory_name: "coreaudio_aac",
        label: "AAC",
        pipeline_fragment: "CoreAudio AAC 160 kbps".to_owned(),
    })
}

struct MicMonitorCbState {
    gate: parking_lot::Mutex<(AudioNoiseGate, Vec<f32>)>,
    filter_params: Arc<SharedNoiseFilterParams>,
    level_centi_db: Arc<AtomicI32>,
}

extern "C" fn on_monitor_audio(ctx: *mut c_void, samples: *const f32, sample_count: usize) {
    if ctx.is_null() || samples.is_null() || sample_count < 2 {
        return;
    }
    let state = unsafe { &*(ctx as *const MicMonitorCbState) };
    let slice = unsafe { std::slice::from_raw_parts(samples, sample_count) };
    let mut guard = state.gate.lock();
    let (gate, scratch) = &mut *guard;
    scratch.clear();
    scratch.extend_from_slice(slice);
    let cfg = state.filter_params.snapshot();
    gate.process_interleaved(scratch, 2, cfg);
    let db = compute_rms_dbfs(scratch);
    state
        .level_centi_db
        .store((db * 100.0) as i32, Ordering::Relaxed);
}

pub fn start_coreaudio_level_monitor(
    audio_device: Option<String>,
    filter_params: Arc<SharedNoiseFilterParams>,
    level_centi_db: Arc<AtomicI32>,
    stop: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    thread::Builder::new()
        .name("lecam-coreaudio-meter".to_owned())
        .spawn(move || {
            let uid_c = audio_device
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| CString::new(s).ok());
            let state = Box::new(MicMonitorCbState {
                gate: parking_lot::Mutex::new((
                    AudioNoiseGate::new(48_000),
                    Vec::with_capacity(4096),
                )),
                filter_params,
                level_centi_db,
            });
            let state_ptr = Box::into_raw(state);
            let handle = unsafe {
                lecam_macos_mic_start(
                    uid_c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
                    on_monitor_audio,
                    state_ptr.cast::<c_void>(),
                )
            };
            if handle.is_null() {
                unsafe {
                    drop(Box::from_raw(state_ptr));
                }
                return;
            }
            while !stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(40));
            }
            unsafe {
                lecam_macos_mic_stop(handle);
                drop(Box::from_raw(state_ptr));
            }
        })
        .ok()
}

pub(crate) struct MacOsRecorderStart {
    pub path: PathBuf,
    pub encoder_name: String,
    pub fallback_notice: Option<String>,
    pub tx: Sender<RecorderControlMsg>,
    pub worker: JoinHandle<()>,
}

struct RecAudioCbState {
    gate: parking_lot::Mutex<(AudioNoiseGate, Vec<f32>, Vec<u8>)>,
    noise_filter: MicNoiseFilter,
    video_started: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    mic_level_centi_db: Arc<AtomicI32>,
    audio_tx: Sender<Vec<u8>>,
}

extern "C" fn on_record_audio(ctx: *mut c_void, samples: *const f32, sample_count: usize) {
    if ctx.is_null() || samples.is_null() || sample_count < 2 {
        return;
    }
    let state = unsafe { &*(ctx as *const RecAudioCbState) };
    let slice = unsafe { std::slice::from_raw_parts(samples, sample_count) };
    let mut guard = state.gate.lock();
    let (gate, f32_buf, pcm_buf) = &mut *guard;
    f32_buf.clear();
    f32_buf.extend_from_slice(slice);
    gate.process_interleaved(f32_buf, 2, state.noise_filter);
    let db = compute_rms_dbfs(f32_buf);
    state
        .mic_level_centi_db
        .store((db * 100.0) as i32, Ordering::Relaxed);
    if state.video_started.load(Ordering::Relaxed) && !state.paused.load(Ordering::Relaxed) {
        stereo_f32_to_i16_le_bytes(f32_buf, pcm_buf);
        let _ = state.audio_tx.try_send(pcm_buf.clone());
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn start_macos_recording(
    spec: &RecordSpec,
    width: u32,
    height: u32,
    fps: u32,
    output_dir: &Path,
    paused: Arc<AtomicBool>,
    frames_written: Arc<AtomicU64>,
    mic_level_centi_db: Arc<AtomicI32>,
) -> Result<MacOsRecorderStart> {
    let width = width & !1;
    let height = height & !1;
    let fps = fps.clamp(1, 240);
    if width < 16 || height < 16 {
        bail!("recording dimensions {width}x{height} too small");
    }
    fs::create_dir_all(output_dir)
        .with_context(|| format!("failed creating video dir {}", output_dir.display()))?;

    let mut fallback_notes = Vec::new();
    if spec.container != ContainerFormat::Mp4 {
        fallback_notes.push(format!(
            "macOS native VideoToolbox writes MP4 (switched from {})",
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
    let path_c = CString::new(path.to_string_lossy().as_bytes())
        .context("recording path contained null byte")?;

    let bitrate_kbps = spec.bitrate_kbps.clamp(500, 80_000);
    let want_hevc = spec.codec == VideoCodecPref::Hevc;
    let want_audio = spec.include_audio && !enumerate_coreaudio_microphones().is_empty();
    if spec.include_audio && !want_audio {
        fallback_notes.push("No active macOS microphone found; recording video only".to_owned());
    }

    let mut err_buf = [0 as c_char; 256];
    let mut active_label = if want_hevc {
        "VideoToolbox HEVC"
    } else {
        "VideoToolbox H.264"
    };
    let mut rec_handle = unsafe {
        lecam_macos_rec_start(
            path_c.as_ptr(),
            width,
            height,
            fps,
            bitrate_kbps,
            i32::from(want_hevc),
            i32::from(want_audio),
            err_buf.as_mut_ptr(),
            err_buf.len(),
        )
    };
    if rec_handle.is_null() && want_hevc {
        active_label = "VideoToolbox H.264";
        fallback_notes.push("HEVC unavailable; fell back to VideoToolbox H.264".to_owned());
        rec_handle = unsafe {
            lecam_macos_rec_start(
                path_c.as_ptr(),
                width,
                height,
                fps,
                bitrate_kbps,
                0,
                i32::from(want_audio),
                err_buf.as_mut_ptr(),
                err_buf.len(),
            )
        };
    }
    if rec_handle.is_null() {
        let msg = unsafe { cstr_lossy(err_buf.as_ptr()) };
        return Err(anyhow!(
            "Failed starting macOS AVAssetWriter recorder: {}",
            if msg.is_empty() {
                "unknown VideoToolbox error"
            } else {
                &msg
            }
        ));
    }

    let noise_filter = MicNoiseFilter::from(spec);
    let encoder_name = if want_audio {
        let filter_tag = if noise_filter.enabled {
            " (RNNoise)"
        } else if noise_filter.compressor_enabled || noise_filter.limiter_enabled {
            " (Dynamics)"
        } else {
            ""
        };
        format!("{active_label} + AAC{filter_tag}")
    } else {
        active_label.to_owned()
    };
    let fallback_notice = (!fallback_notes.is_empty()).then(|| fallback_notes.join(" · "));

    let (tx, rx) = bounded::<RecorderControlMsg>(28);
    let rec_raw = rec_handle as usize;
    let audio_device = spec.audio_device.clone();
    let fw_bg = Arc::clone(&frames_written);

    let worker = thread::Builder::new()
        .name("lecam-vt-recorder".to_owned())
        .spawn(move || {
            let (audio_tx, audio_rx) = bounded::<Vec<u8>>(48);
            let video_started = Arc::new(AtomicBool::new(false));
            let mut mic_handle: *mut c_void = std::ptr::null_mut();
            let mut mic_state_ptr: *mut RecAudioCbState = std::ptr::null_mut();

            if want_audio {
                let uid_c = audio_device
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .and_then(|s| CString::new(s).ok());
                let st = Box::new(RecAudioCbState {
                    gate: parking_lot::Mutex::new((
                        AudioNoiseGate::new(48_000),
                        Vec::with_capacity(4096),
                        Vec::with_capacity(8192),
                    )),
                    noise_filter,
                    video_started: Arc::clone(&video_started),
                    paused: Arc::clone(&paused),
                    mic_level_centi_db,
                    audio_tx,
                });
                mic_state_ptr = Box::into_raw(st);
                mic_handle = unsafe {
                    lecam_macos_mic_start(
                        uid_c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
                        on_record_audio,
                        mic_state_ptr.cast::<c_void>(),
                    )
                };
            }

            let handle = rec_raw as *mut c_void;
            let mut clock = crate::dsp::RecordingClock::new(fps);
            let mut sample_offset = 0u64;
            let mut is_paused = false;

            while let Ok(msg) = rx.recv() {
                while let Ok(pcm) = audio_rx.try_recv() {
                    if !clock.is_started() {
                        continue;
                    }
                    let sample_frames = (pcm.len() / 4) as u64;
                    if sample_frames == 0 {
                        continue;
                    }
                    let rc = unsafe {
                        lecam_macos_rec_write_pcm16(handle, pcm.as_ptr(), pcm.len(), sample_offset)
                    };
                    if rc == 0 {
                        sample_offset += sample_frames;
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
                        let pts_us = clock.next_video_pts_us(std::time::Instant::now());
                        let rc = unsafe {
                            lecam_macos_rec_write_nv12(
                                handle,
                                frame.nv12.as_ptr(),
                                frame.nv12.len(),
                                pts_us,
                            )
                        };
                        if rc == 0 {
                            video_started.store(true, Ordering::Relaxed);
                            fw_bg.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }

            if !mic_handle.is_null() {
                unsafe {
                    lecam_macos_mic_stop(mic_handle);
                }
            }
            if !mic_state_ptr.is_null() {
                unsafe {
                    drop(Box::from_raw(mic_state_ptr));
                }
            }
            unsafe {
                lecam_macos_rec_finish(handle);
            }
        })
        .context("failed spawning macOS VideoToolbox recorder thread")?;

    Ok(MacOsRecorderStart {
        path,
        encoder_name,
        fallback_notice,
        tx,
        worker,
    })
}
