//! Studio-grade real-time microphone DSP (100% pure Rust, zero external C libraries):
//! 1. **2nd-order Butterworth high-pass filter** (`85 Hz`) — removes AC hum, fan rumble, and desk bumps
//!    with maximally flat passband response.
//! 2. **Built-in RNNoise neural speech denoiser** (`nnnoiseless`, pure-Rust port of Xiph RNNoise
//!    with embedded model weights) — suppresses fan, keyboard, and room hiss *during* active speech
//!    without voice distortion on every Linux distro, macOS, and Windows out of the box.
//! 3. **Smooth hysteresis envelope noise gate** (`3 ms` env attack / `35 ms` env decay, `4 dB`
//!    hysteresis, `130 ms` hold, `6 ms` attack / `180 ms` release) — gently silences residual noise
//!    below the user's dBFS threshold between phrases with zero zero-crossing buzzing.

use std::{
    f32::consts::PI,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(feature = "bundled-rnnoise")]
use std::collections::VecDeque;

use crate::recorder::MicNoiseFilter;

/// Returns `true` when the built-in pure-Rust RNNoise neural denoiser (`nnnoiseless`) is compiled in.
pub fn rnnoise_available() -> bool {
    cfg!(feature = "bundled-rnnoise")
}

/// Stereo 48 kHz pure-Rust RNNoise processor (`nnnoiseless`) with constant 10 ms (`480`-sample)
/// FIFO framing so arbitrary GStreamer buffer sizes are denoised seamlessly with zero clicks.
#[cfg(feature = "bundled-rnnoise")]
struct RnnoiseStereo {
    states: [Box<nnnoiseless::DenoiseState<'static>>; 2],
    in_fifo: [VecDeque<f32>; 2],
    out_fifo: [VecDeque<f32>; 2],
    in_frame: [f32; nnnoiseless::DenoiseState::FRAME_SIZE],
    out_frame: [f32; nnnoiseless::DenoiseState::FRAME_SIZE],
    /// Smoothed neural VAD probability across channels (`0.0..=1.0`).
    last_vad: f32,
    /// Remaining 10 ms frames of VAD grace period (200 ms = 20 frames) so word endings stay natural.
    vad_grace_frames: u32,
    /// Smooth per-sample VAD attenuation gain (`vad_floor..=1.0`).
    vad_gain: f32,
}

#[cfg(feature = "bundled-rnnoise")]
impl RnnoiseStereo {
    const FRAME_SIZE: usize = nnnoiseless::DenoiseState::FRAME_SIZE;
    const SAMPLE_RATE: f32 = 48_000.0;

    fn new() -> Self {
        let n = Self::FRAME_SIZE;
        let mut out0 = VecDeque::with_capacity(n * 4);
        let mut out1 = VecDeque::with_capacity(n * 4);
        out0.resize(n, 0.0);
        out1.resize(n, 0.0);
        Self {
            states: [
                nnnoiseless::DenoiseState::new(),
                nnnoiseless::DenoiseState::new(),
            ],
            in_fifo: [
                VecDeque::with_capacity(n * 4),
                VecDeque::with_capacity(n * 4),
            ],
            out_fifo: [out0, out1],
            in_frame: [0.0; Self::FRAME_SIZE],
            out_frame: [0.0; Self::FRAME_SIZE],
            last_vad: 0.0,
            vad_grace_frames: 0,
            vad_gain: 1.0,
        }
    }

    fn reset(&mut self) {
        let n = Self::FRAME_SIZE;
        self.states = [
            nnnoiseless::DenoiseState::new(),
            nnnoiseless::DenoiseState::new(),
        ];
        for ch in 0..2 {
            self.in_fifo[ch].clear();
            self.out_fifo[ch].clear();
            self.out_fifo[ch].resize(n, 0.0);
        }
        self.last_vad = 0.0;
        self.vad_grace_frames = 0;
        self.vad_gain = 1.0;
    }

    fn process_interleaved(
        &mut self,
        samples: &mut [f32],
        channels: usize,
        wet: f32,
        vad_threshold: f32,
        vad_floor_gain: f32,
    ) {
        let n = Self::FRAME_SIZE;
        let wet = wet.clamp(0.0, 1.0);
        let dry = 1.0 - wet;
        let attack_coeff = coeff_for_ms(Self::SAMPLE_RATE, 8.0);
        let release_coeff = coeff_for_ms(Self::SAMPLE_RATE, 180.0);
        // 20 frames * 10 ms = 200 ms grace period after speech ends
        const GRACE_FRAMES: u32 = 20;

        for frame in samples.chunks_exact_mut(channels) {
            let mut ran_block = false;
            let mut block_vad = 0.0f32;

            for ch in 0..channels.min(2) {
                let dry_sample = frame[ch];
                // RNNoise expects float samples scaled to 16-bit PCM range (-32768..+32767)
                self.in_fifo[ch].push_back(dry_sample * 32_768.0);
                if self.in_fifo[ch].len() >= n {
                    for slot in &mut self.in_frame {
                        *slot = self.in_fifo[ch].pop_front().unwrap_or(0.0);
                    }
                    let vad = self.states[ch].process_frame(&mut self.out_frame, &self.in_frame);
                    block_vad = block_vad.max(vad);
                    ran_block = true;
                    for &s in &self.out_frame {
                        self.out_fifo[ch].push_back((s / 32_768.0).clamp(-1.0, 1.0));
                    }
                }
            }

            if ran_block {
                self.last_vad = block_vad;
                if block_vad >= vad_threshold {
                    self.vad_grace_frames = GRACE_FRAMES;
                } else if self.vad_grace_frames > 0 {
                    self.vad_grace_frames -= 1;
                }
            }

            let target_vad_gain = if self.vad_grace_frames > 0 || self.last_vad >= vad_threshold {
                1.0
            } else {
                vad_floor_gain
            };
            let coeff = if target_vad_gain > self.vad_gain {
                attack_coeff
            } else {
                release_coeff
            };
            self.vad_gain = coeff * self.vad_gain + (1.0 - coeff) * target_vad_gain;

            for ch in 0..channels.min(2) {
                let dry_sample = frame[ch];
                let denoised = self.out_fifo[ch].pop_front().unwrap_or(dry_sample) * self.vad_gain;
                frame[ch] = dry_sample * dry + denoised * wet;
            }
        }
    }
}

/// Lock-free shared microphone DSP parameters so UI changes take effect immediately on the
/// live audio thread without restarting the GStreamer pipeline.
#[derive(Debug)]
pub struct SharedNoiseFilterParams {
    enabled: AtomicBool,
    threshold_db: AtomicI32,
    highpass_hz: AtomicU32,
    ratio: AtomicU32,
    compressor_enabled: AtomicBool,
    limiter_enabled: AtomicBool,
}

impl SharedNoiseFilterParams {
    pub fn new(filter: MicNoiseFilter) -> Arc<Self> {
        Arc::new(Self {
            enabled: AtomicBool::new(filter.enabled),
            threshold_db: AtomicI32::new(filter.threshold_db),
            highpass_hz: AtomicU32::new(filter.highpass_hz),
            ratio: AtomicU32::new(filter.ratio),
            compressor_enabled: AtomicBool::new(filter.compressor_enabled),
            limiter_enabled: AtomicBool::new(filter.limiter_enabled),
        })
    }

    pub fn update(&self, filter: MicNoiseFilter) {
        self.enabled.store(filter.enabled, Ordering::Relaxed);
        self.threshold_db
            .store(filter.threshold_db, Ordering::Relaxed);
        self.highpass_hz
            .store(filter.highpass_hz, Ordering::Relaxed);
        self.ratio.store(filter.ratio, Ordering::Relaxed);
        self.compressor_enabled
            .store(filter.compressor_enabled, Ordering::Relaxed);
        self.limiter_enabled
            .store(filter.limiter_enabled, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> MicNoiseFilter {
        MicNoiseFilter {
            enabled: self.enabled.load(Ordering::Relaxed),
            threshold_db: self.threshold_db.load(Ordering::Relaxed),
            highpass_hz: self.highpass_hz.load(Ordering::Relaxed),
            ratio: self.ratio.load(Ordering::Relaxed),
            compressor_enabled: self.compressor_enabled.load(Ordering::Relaxed),
            limiter_enabled: self.limiter_enabled.load(Ordering::Relaxed),
        }
    }
}

/// 2nd-order Butterworth biquad high-pass filter (stereo direct form II transposed).
#[derive(Clone, Debug)]
struct BiquadHighPass {
    sample_rate: f32,
    cutoff_hz: f32,
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: [f32; 2],
    z2: [f32; 2],
}

impl BiquadHighPass {
    fn new(sample_rate: f32, cutoff_hz: f32) -> Self {
        let mut s = Self {
            sample_rate: sample_rate.max(8000.0),
            cutoff_hz: 0.0,
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: [0.0; 2],
            z2: [0.0; 2],
        };
        s.set_cutoff(cutoff_hz);
        s
    }

    fn set_cutoff(&mut self, cutoff_hz: f32) {
        let clamped = cutoff_hz.clamp(20.0, self.sample_rate * 0.4);
        if (self.cutoff_hz - clamped).abs() < 0.25 {
            return;
        }
        self.cutoff_hz = clamped;
        let w0 = 2.0 * PI * clamped / self.sample_rate;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        // Q = 1 / sqrt(2) for maximally flat Butterworth response (zero passband ripple)
        let alpha = sin_w0 / std::f32::consts::SQRT_2;
        let a0 = 1.0 + alpha;
        self.b0 = ((1.0 + cos_w0) * 0.5) / a0;
        self.b1 = -(1.0 + cos_w0) / a0;
        self.b2 = ((1.0 + cos_w0) * 0.5) / a0;
        self.a1 = (-2.0 * cos_w0) / a0;
        self.a2 = (1.0 - alpha) / a0;
    }

    #[inline]
    fn process_sample(&mut self, ch: usize, x: f32) -> f32 {
        let y = self.b0 * x + self.z1[ch];
        self.z1[ch] = self.b1 * x - self.a1 * y + self.z2[ch];
        self.z2[ch] = self.b2 * x - self.a2 * y;
        y
    }

    fn reset(&mut self) {
        self.z1 = [0.0; 2];
        self.z2 = [0.0; 2];
    }
}

/// Real-time stereo microphone processor: Butterworth HPF + bundled RNNoise AI + hysteresis gate
/// + soft-knee vocal compressor + `-1 dBFS` brickwall peak limiter.
pub struct AudioNoiseGate {
    sample_rate: f32,
    hpf: BiquadHighPass,
    #[cfg(feature = "bundled-rnnoise")]
    rnnoise: Option<RnnoiseStereo>,
    /// Running smoothed peak envelope of the signal (for gate).
    envelope: f32,
    /// Smoothed linear gain currently applied by gate (`floor_gain ..= 1.0`).
    gain: f32,
    /// Whether the gate is currently latched open (for hysteresis).
    gate_open: bool,
    /// Remaining hold samples before release begins after signal falls below close threshold.
    hold_remaining: u32,
    /// Smoothed RMS/peak detector for the soft-knee vocal compressor.
    comp_env: f32,
    /// Smoothed gain reduction for the `-1 dBFS` brickwall peak limiter.
    limiter_gain: f32,
    was_noise_enabled: bool,
}

impl AudioNoiseGate {
    pub fn new(sample_rate: u32) -> Self {
        let sr = (sample_rate.max(8000)) as f32;
        #[cfg(feature = "bundled-rnnoise")]
        let rnnoise = (sample_rate == 48_000).then(RnnoiseStereo::new);
        Self {
            sample_rate: sr,
            hpf: BiquadHighPass::new(sr, 85.0),
            #[cfg(feature = "bundled-rnnoise")]
            rnnoise,
            envelope: 0.0,
            gain: 1.0,
            gate_open: false,
            hold_remaining: 0,
            comp_env: 0.0,
            limiter_gain: 1.0,
            was_noise_enabled: false,
        }
    }

    /// Processes interleaved `F32LE` audio samples in place (`channels` is typically 2).
    pub fn process_interleaved(
        &mut self,
        samples: &mut [f32],
        channels: usize,
        cfg: MicNoiseFilter,
    ) {
        let channels = channels.max(1);
        if !cfg.enabled && self.was_noise_enabled {
            self.hpf.reset();
            #[cfg(feature = "bundled-rnnoise")]
            if let Some(rn) = &mut self.rnnoise {
                rn.reset();
            }
            self.envelope = 0.0;
            self.gain = 1.0;
            self.gate_open = false;
            self.hold_remaining = 0;
            self.was_noise_enabled = false;
        }
        if !cfg.any_active() {
            self.comp_env = 0.0;
            self.limiter_gain = 1.0;
            return;
        }

        if cfg.enabled {
            self.was_noise_enabled = true;

            // 1. High-pass filter first to remove AC hum and low-end laptop fan rumble
            let use_hpf = cfg.highpass_hz >= 20;
            if use_hpf {
                self.hpf.set_cutoff(cfg.highpass_hz as f32);
            }
            for frame in samples.chunks_exact_mut(channels) {
                for (ch, sample) in frame.iter_mut().enumerate() {
                    let mut x = *sample;
                    if !x.is_finite() {
                        x = 0.0;
                    }
                    if use_hpf && ch < 2 {
                        x = self.hpf.process_sample(ch, x);
                    }
                    *sample = x;
                }
            }

            // 2. Neural speech denoising (pure-Rust RNNoise + gentle neural VAD grace period)
            #[cfg(feature = "bundled-rnnoise")]
            let has_rnnoise = if let Some(rn) = &mut self.rnnoise {
                let (wet, vad_threshold, vad_floor_db) = match cfg.ratio {
                    0..=4 => (0.85, 0.15, -10.0), // Gentle: retains natural room feel
                    5..=8 => (1.00, 0.25, -20.0), // Balanced: crisp voice + quiet room floor
                    _ => (1.00, 0.40, -34.0),     // Strong: aggressive fan/keyboard suppression
                };
                rn.process_interleaved(
                    samples,
                    channels,
                    wet,
                    vad_threshold,
                    db_to_linear(vad_floor_db),
                );
                true
            } else {
                false
            };
            #[cfg(not(feature = "bundled-rnnoise"))]
            let has_rnnoise = false;

            // 3. Smooth hysteresis envelope gate for residual noise below threshold between phrases.
            if !(has_rnnoise && cfg.threshold_db <= -60) {
                let open_db = (cfg.threshold_db.clamp(-60, -6)) as f32;
                let open_thresh = db_to_linear(open_db);
                let close_thresh = db_to_linear(open_db - 4.0);

                let floor_db = match cfg.ratio {
                    0..=4 => -14.0,
                    5..=8 => -26.0,
                    _ => -44.0,
                };
                let floor_gain = db_to_linear(floor_db);

                let env_attack = coeff_for_ms(self.sample_rate, 3.0);
                let env_decay = coeff_for_ms(self.sample_rate, 35.0);
                let gain_attack = coeff_for_ms(self.sample_rate, 6.0);
                let gain_release = coeff_for_ms(self.sample_rate, 180.0);
                let hold_samples = (self.sample_rate * 0.130) as u32;

                for frame in samples.chunks_exact_mut(channels) {
                    let mut peak = 0.0f32;
                    for &sample in frame.iter() {
                        peak = peak.max(sample.abs());
                    }

                    let env_coeff = if peak > self.envelope {
                        env_attack
                    } else {
                        env_decay
                    };
                    self.envelope = env_coeff * self.envelope + (1.0 - env_coeff) * peak;

                    if self.envelope >= open_thresh {
                        self.gate_open = true;
                        self.hold_remaining = hold_samples;
                    } else if self.gate_open {
                        if self.envelope >= close_thresh {
                            self.hold_remaining = hold_samples;
                        } else if self.hold_remaining > 0 {
                            self.hold_remaining -= 1;
                        } else {
                            self.gate_open = false;
                        }
                    }

                    let target_gain = if self.gate_open { 1.0 } else { floor_gain };
                    let g_coeff = if target_gain > self.gain {
                        gain_attack
                    } else {
                        gain_release
                    };
                    self.gain = g_coeff * self.gain + (1.0 - g_coeff) * target_gain;

                    for sample in frame.iter_mut() {
                        *sample *= self.gain;
                    }
                }
            }
        }

        // 4. Soft-knee vocal dynamics compressor (-18 dBFS threshold, 3:1 ratio, 6 dB knee, +3 dB makeup)
        if cfg.compressor_enabled {
            let comp_attack = coeff_for_ms(self.sample_rate, 8.0);
            let comp_release = coeff_for_ms(self.sample_rate, 120.0);
            let threshold_db = -18.0f32;
            let knee_db = 6.0f32;
            let ratio = 3.0f32;
            let makeup_lin = db_to_linear(3.0);

            for frame in samples.chunks_exact_mut(channels) {
                let mut peak = 0.0f32;
                for &s in frame.iter() {
                    if s.is_finite() {
                        peak = peak.max(s.abs());
                    }
                }
                let coeff = if peak > self.comp_env {
                    comp_attack
                } else {
                    comp_release
                };
                self.comp_env = coeff * self.comp_env + (1.0 - coeff) * peak;

                let level_db = 20.0 * self.comp_env.max(1e-6).log10();
                let over = level_db - threshold_db;
                let gain_reduction_db = if over <= -knee_db * 0.5 {
                    0.0
                } else if over >= knee_db * 0.5 {
                    over * (1.0 - 1.0 / ratio)
                } else {
                    let x = over + knee_db * 0.5;
                    (1.0 - 1.0 / ratio) * (x * x) / (2.0 * knee_db)
                };
                let total_gain = db_to_linear(-gain_reduction_db) * makeup_lin;
                for s in frame.iter_mut() {
                    *s = (*s * total_gain).clamp(-1.0, 1.0);
                }
            }
        }

        // 5. -1.0 dBFS brickwall peak limiter (prevents digital clipping when laughing/leaning in)
        if cfg.limiter_enabled {
            let ceiling = db_to_linear(-1.0); // ~0.89125
            let lim_release = coeff_for_ms(self.sample_rate, 60.0);

            for frame in samples.chunks_exact_mut(channels) {
                let mut peak = 0.0f32;
                for &s in frame.iter() {
                    if s.is_finite() {
                        peak = peak.max(s.abs());
                    }
                }
                let needed_gain = if peak > ceiling { ceiling / peak } else { 1.0 };
                if needed_gain < self.limiter_gain {
                    // Instantaneous attack so transients never exceed -1.0 dBFS
                    self.limiter_gain = needed_gain;
                } else {
                    self.limiter_gain =
                        lim_release * self.limiter_gain + (1.0 - lim_release) * needed_gain;
                }
                for s in frame.iter_mut() {
                    *s = (*s * self.limiter_gain).clamp(-ceiling, ceiling);
                }
            }
        }
    }
}

#[inline]
fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

#[inline]
fn coeff_for_ms(sample_rate: f32, ms: f32) -> f32 {
    (-1.0 / (sample_rate * (ms * 0.001).max(0.0001))).exp()
}

/// Computes the RMS level of interleaved `f32` audio samples in dBFS, clamped to `-60.0..=0.0`.
pub fn compute_rms_dbfs(interleaved: &[f32]) -> f32 {
    if interleaved.is_empty() {
        return -60.0;
    }
    let mut sum_sq = 0.0f64;
    for &s in interleaved {
        let v = if s.is_finite() { f64::from(s) } else { 0.0 };
        sum_sq += v * v;
    }
    let rms = (sum_sq / interleaved.len() as f64).sqrt();
    if rms <= 1e-6 {
        -60.0
    } else {
        (20.0 * rms.log10() as f32).clamp(-60.0, 0.0)
    }
}

/// Converts arbitrary interleaved `f32` microphone audio (`src_rate`, `src_channels`) into
/// 48 kHz interleaved stereo `f32` ready for `AudioNoiseGate` (pure-Rust RNNoise requires 48 kHz).
pub fn resample_to_stereo_48k(
    input_f32: &[f32],
    src_rate: u32,
    src_channels: usize,
    out_stereo_48k: &mut Vec<f32>,
) {
    out_stereo_48k.clear();
    let ch = src_channels.max(1);
    let src_frames = input_f32.len() / ch;
    if src_frames == 0 || src_rate == 0 {
        return;
    }

    if src_rate == 48_000 {
        out_stereo_48k.reserve(src_frames * 2);
        for frame in input_f32.chunks_exact(ch) {
            let l = frame[0];
            let r = if ch >= 2 { frame[1] } else { l };
            out_stereo_48k.push(l);
            out_stereo_48k.push(r);
        }
        return;
    }

    let out_frames = ((src_frames as u64) * 48_000).div_ceil(u64::from(src_rate)) as usize;
    out_stereo_48k.reserve(out_frames * 2);
    let ratio = src_rate as f64 / 48_000.0;
    let last_idx = src_frames.saturating_sub(1);

    for i in 0..out_frames {
        let pos = i as f64 * ratio;
        let idx0 = (pos.floor() as usize).min(last_idx);
        let idx1 = (idx0 + 1).min(last_idx);
        let frac = (pos - idx0 as f64) as f32;

        let l0 = input_f32[idx0 * ch];
        let l1 = input_f32[idx1 * ch];
        let r0 = if ch >= 2 {
            input_f32[idx0 * ch + 1]
        } else {
            l0
        };
        let r1 = if ch >= 2 {
            input_f32[idx1 * ch + 1]
        } else {
            l1
        };

        out_stereo_48k.push(l0 + (l1 - l0) * frac);
        out_stereo_48k.push(r0 + (r1 - r0) * frac);
    }
}

/// Converts interleaved `f32` audio (`-1.0..=1.0`) into packed little-endian signed 16-bit PCM bytes.
pub fn stereo_f32_to_i16_le_bytes(interleaved: &[f32], out_bytes: &mut Vec<u8>) {
    out_bytes.clear();
    out_bytes.reserve(interleaved.len() * 2);
    for &s in interleaved {
        let clamped = if s.is_finite() {
            s.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let q = (clamped * 32_767.0).round() as i16;
        out_bytes.extend_from_slice(&q.to_le_bytes());
    }
}

/// Wall-clock variable-frame-rate (VFR) presentation timestamp tracker shared across
/// recording backends (Windows Media Foundation, macOS AVAssetWriter, Linux GStreamer).
///
/// Webcams, phone links, and AI-filtered pipelines frequently deliver fewer frames per second
/// than the nominal negotiated rate (e.g., 15 fps in dim light on a 30 fps profile). Stamping
/// video frames with fixed `frame_index / nominal_fps` causes video to play back at 2x speed and
/// freeze while audio continues. `RecordingClock` anchors `t = 0` on the first accepted video
/// frame, excludes pause intervals, and emits real monotonic timestamps matching audio time.
#[derive(Debug)]
pub struct RecordingClock {
    anchor: Option<Instant>,
    paused_total: Duration,
    pause_started: Option<Instant>,
    last_pts_ns: Option<u64>,
    default_frame_ns: u64,
}

impl RecordingClock {
    pub fn new(nominal_fps: u32) -> Self {
        let fps = nominal_fps.clamp(1, 240);
        Self {
            anchor: None,
            paused_total: Duration::ZERO,
            pause_started: None,
            last_pts_ns: None,
            default_frame_ns: 1_000_000_000 / u64::from(fps),
        }
    }

    /// Returns `true` once the first video frame has anchored `t = 0`.
    /// Audio packets arriving before this moment should be discarded so A/V start in sync.
    pub fn is_started(&self) -> bool {
        self.anchor.is_some()
    }

    /// Updates pause state at instant `now` so paused intervals are excluded from media PTS.
    pub fn set_paused(&mut self, paused: bool, now: Instant) {
        if paused {
            if self.anchor.is_some() && self.pause_started.is_none() {
                self.pause_started = Some(now);
            }
        } else if let Some(ps) = self.pause_started.take() {
            self.paused_total = self
                .paused_total
                .saturating_add(now.saturating_duration_since(ps));
        }
    }

    /// Computes `(pts_ns, duration_ns)` for a video frame arriving at `now`.
    /// Guaranteed strictly monotonic (`>= prev + 1 ms`).
    pub fn next_video_pts_and_dur_ns(&mut self, now: Instant) -> (u64, u64) {
        let Some(anchor) = self.anchor else {
            self.anchor = Some(now);
            self.last_pts_ns = Some(0);
            return (0, self.default_frame_ns);
        };

        let extra_pause = self
            .pause_started
            .map_or(Duration::ZERO, |ps| now.saturating_duration_since(ps));
        let active_ns = now
            .saturating_duration_since(anchor)
            .saturating_sub(self.paused_total.saturating_add(extra_pause))
            .as_nanos()
            .min(u64::MAX as u128) as u64;

        let prev = self.last_pts_ns.unwrap_or(0);
        let pts_ns = if active_ns <= prev {
            prev.saturating_add(1_000_000)
        } else {
            active_ns
        };
        let dur_ns = pts_ns.saturating_sub(prev).clamp(1_000_000, 1_000_000_000);
        self.last_pts_ns = Some(pts_ns);
        (pts_ns, dur_ns)
    }

    /// Windows Media Foundation helper: returns `(sample_time_100ns, duration_100ns)`.
    #[allow(dead_code)]
    pub fn next_video_pts_and_dur_100ns(&mut self, now: Instant) -> (i64, i64) {
        let (pts_ns, dur_ns) = self.next_video_pts_and_dur_ns(now);
        ((pts_ns / 100) as i64, (dur_ns / 100).max(10_000) as i64)
    }

    /// macOS `AVAssetWriter` helper: returns `pts_us` (`CMTimeMake(pts_us, 1_000_000)`).
    #[allow(dead_code)]
    pub fn next_video_pts_us(&mut self, now: Instant) -> i64 {
        let (pts_ns, _) = self.next_video_pts_and_dur_ns(now);
        (pts_ns / 1_000) as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rnnoise_and_gate_suppress_stationary_noise_while_keeping_voice_clean() {
        assert!(
            rnnoise_available(),
            "bundled-rnnoise feature should be enabled by default"
        );

        let sr = 48_000u32;
        let mut gate = AudioNoiseGate::new(sr);
        let cfg = MicNoiseFilter {
            enabled: true,
            threshold_db: -42,
            highpass_hz: 85,
            ratio: 6,
            compressor_enabled: false,
            limiter_enabled: false,
        };

        // 1. Feed 0.8s of realistic stationary laptop fan / room pink noise (~-30 dB RMS, well
        // above the -42 dB gate threshold) and verify bundled pure-Rust RNNoise crushes it cleanly.
        let n_noise_frames = (sr as usize) * 8 / 10;
        let mut fan_noise = vec![0.0f32; n_noise_frames * 2];
        let mut rng: u32 = 0x1234_5678;
        let mut lp = 0.0f32;
        for i in 0..n_noise_frames {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let white = ((rng >> 9) as f32 / (1u32 << 23) as f32) * 2.0 - 1.0;
            // 1-pole low-pass (~1.5 kHz) approximates real laptop fan / AC room noise spectrum
            lp = 0.82 * lp + 0.18 * white;
            let sample = lp * db_to_linear(-16.0);
            fan_noise[i * 2] = sample;
            fan_noise[i * 2 + 1] = sample;
        }
        let in_rms = (fan_noise.iter().map(|x| x * x).sum::<f32>() / fan_noise.len() as f32).sqrt();
        let in_db = 20.0 * in_rms.max(1e-9).log10();

        gate.process_interleaved(&mut fan_noise, 2, cfg);

        let tail = &fan_noise[fan_noise.len() - 9600..];
        let tail_rms = (tail.iter().map(|x| x * x).sum::<f32>() / tail.len() as f32).sqrt();
        let tail_db = 20.0 * tail_rms.max(1e-9).log10();
        let attenuation_db = in_db - tail_db;

        assert!(
            attenuation_db > 15.0,
            "expected bundled RNNoise to suppress stationary fan noise by >15 dB (in={in_db:.1} dB, out={tail_db:.1} dB, atten={attenuation_db:.1} dB)"
        );

        // 2. Feed 0.5s of pure vocal harmonic signal (300 Hz + 600 Hz) at -14 dB and verify it passes cleanly
        let voice_amp = db_to_linear(-14.0);
        let n_frames = (sr / 2) as usize;
        let mut voice = vec![0.0f32; n_frames * 2];
        for i in 0..n_frames {
            let t = i as f32 / sr as f32;
            let v = (0.7 * (2.0 * PI * 300.0 * t).sin() + 0.3 * (2.0 * PI * 600.0 * t).sin())
                * voice_amp;
            voice[i * 2] = v;
            voice[i * 2 + 1] = v;
        }
        gate.process_interleaved(&mut voice, 2, cfg);

        let steady = &voice[voice.len() - 9600..];
        let voice_rms = (steady.iter().map(|x| x * x).sum::<f32>() / steady.len() as f32).sqrt();
        let voice_db = 20.0 * voice_rms.max(1e-9).log10();
        assert!(
            voice_db > -24.0,
            "expected vocal tone to pass cleanly without attenuation, got {voice_db:.1} dB"
        );
    }

    #[test]
    fn vocal_compressor_evens_dynamics_and_limiter_caps_peaks_at_minus_1_dbfs() {
        let sr = 48_000u32;
        let mut proc = AudioNoiseGate::new(sr);
        let cfg = MicNoiseFilter {
            enabled: false,
            threshold_db: -38,
            highpass_hz: 85,
            ratio: 6,
            compressor_enabled: true,
            limiter_enabled: true,
        };

        // Feed loud +3 dBFS hot sine peaks and verify brickwall limiter clamps strictly <= -1.0 dBFS
        let n_frames = (sr / 5) as usize;
        let mut hot = vec![0.0f32; n_frames * 2];
        for i in 0..n_frames {
            let t = i as f32 / sr as f32;
            let v = (2.0 * PI * 440.0 * t).sin() * 1.4;
            hot[i * 2] = v;
            hot[i * 2 + 1] = v;
        }
        proc.process_interleaved(&mut hot, 2, cfg);

        let ceiling = db_to_linear(-1.0) + 1e-4;
        let max_peak = hot.iter().map(|x| x.abs()).fold(0.0f32, f32::max);
        assert!(
            max_peak <= ceiling,
            "expected limiter to cap peaks at <= {ceiling:.4} (-1 dBFS), got {max_peak:.4}"
        );
    }

    #[test]
    fn audio_resample_and_pcm_conversion_produce_clean_48k_stereo() {
        // 44.1 kHz mono 440 Hz sine -> 48 kHz stereo f32 -> PCM16 bytes + RMS dBFS
        let src_rate = 44_100u32;
        let src_frames = 441usize; // 10 ms
        let mono: Vec<f32> = (0..src_frames)
            .map(|i| (2.0 * PI * 440.0 * (i as f32 / src_rate as f32)).sin() * 0.5)
            .collect();
        let mut stereo = Vec::new();
        resample_to_stereo_48k(&mono, src_rate, 1, &mut stereo);
        assert_eq!(stereo.len(), 480 * 2);
        // L and R channels must match for mono upmix
        assert!((stereo[20] - stereo[21]).abs() < 1e-6);

        let rms_db = compute_rms_dbfs(&stereo);
        assert!(
            (-10.5..=-7.5).contains(&rms_db),
            "0.5 amplitude sine should be around -9 dBFS, got {rms_db:.2}"
        );

        let mut pcm = Vec::new();
        stereo_f32_to_i16_le_bytes(&stereo, &mut pcm);
        assert_eq!(pcm.len(), stereo.len() * 2);
    }

    #[test]
    fn recording_clock_tracks_real_vfr_duration_and_excludes_pauses() {
        // Nominal 30 fps profile, but camera actually delivers 15 fps (~66.67 ms/frame) for 6 s.
        let mut clock = RecordingClock::new(30);
        assert!(!clock.is_started());

        let t0 = Instant::now();
        let (pts0, dur0) = clock.next_video_pts_and_dur_100ns(t0);
        assert!(clock.is_started());
        assert_eq!(pts0, 0);
        assert_eq!(dur0, 333_333); // 1/30s default for initial frame

        // 90 more frames at 66.666 ms each = 6.0 s real time (NOT 3.0 s!)
        let mut last_pts = 0i64;
        for i in 1..=90u64 {
            let ti = t0 + Duration::from_micros(i * 66_667);
            let (pts, dur) = clock.next_video_pts_and_dur_100ns(ti);
            assert!(pts > last_pts, "PTS must be strictly monotonic");
            assert!(
                (660_000..=675_000).contains(&dur),
                "Expected ~66.67 ms duration, got {dur} (100ns)"
            );
            last_pts = pts;
        }
        let secs = last_pts as f64 / 10_000_000.0;
        assert!(
            (5.95..=6.05).contains(&secs),
            "15 fps over 6s must span ~6.0s (not 3.0s!), got {secs:.3}s"
        );

        // Pause for 5 seconds, then resume and submit a frame 100 ms later -> PTS advances only 100 ms.
        let pause_at = t0 + Duration::from_secs(6);
        clock.set_paused(true, pause_at);
        let resume_at = pause_at + Duration::from_secs(5);
        clock.set_paused(false, resume_at);
        let after_resume = resume_at + Duration::from_millis(100);
        let pts_us = clock.next_video_pts_us(after_resume);
        let secs_after = pts_us as f64 / 1_000_000.0;
        assert!(
            (6.05..=6.15).contains(&secs_after),
            "Pause interval must be excluded from media PTS, got {secs_after:.3}s"
        );

        // Duplicate instant still remains strictly monotonic (+1 ms)
        let pts_dup_us = clock.next_video_pts_us(after_resume);
        assert!(pts_dup_us > pts_us);
    }
}
