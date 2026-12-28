//! Studio-grade real-time microphone DSP:
//! 1. **2nd-order Butterworth high-pass filter** (`85 Hz`) — removes AC hum, fan rumble, and desk bumps
//!    with maximally flat passband response.
//! 2. **RNNoise neural speech denoiser** (dynamically loaded from `librnnoise.so.0` — the same Xiph
//!    recurrent neural network OBS Studio uses) — suppresses fan, keyboard, and room hiss *during*
//!    active speech without voice distortion, gracefully falling back if `librnnoise` is absent.
//! 3. **Smooth hysteresis envelope noise gate** (`3 ms` env attack / `35 ms` env decay, `4 dB`
//!    hysteresis, `130 ms` hold, `6 ms` attack / `180 ms` release) — gently silences residual noise
//!    below the user's dBFS threshold between phrases with zero zero-crossing buzzing.

use std::{
    collections::VecDeque,
    f32::consts::PI,
    ffi::{CStr, c_int, c_void},
    ptr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering},
    },
};

use crate::recorder::MicNoiseFilter;

/// Dynamically loaded `librnnoise.so.0` C ABI table.
struct RnnoiseLib {
    frame_size: usize,
    create: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    destroy: unsafe extern "C" fn(*mut c_void),
    process_frame: unsafe extern "C" fn(*mut c_void, *mut f32, *const f32) -> f32,
}

// SAFETY: `RnnoiseLib` stores immutable function pointers resolved once from `librnnoise.so.0`
// (whose handle stays open for the lifetime of the process). Each `DenoiseState*` created via
// `create` is owned exclusively by a single `RnnoiseStereo` instance.
unsafe impl Send for RnnoiseLib {}
unsafe impl Sync for RnnoiseLib {}

fn load_rnnoise_lib() -> Option<&'static RnnoiseLib> {
    static LIB: OnceLock<Option<RnnoiseLib>> = OnceLock::new();
    LIB.get_or_init(|| {
        const CANDIDATES: &[&CStr] = &[c"librnnoise.so.0", c"librnnoise.so"];
        for name in CANDIDATES {
            // SAFETY: Valid NUL-terminated library name passed to `dlopen`.
            let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if handle.is_null() {
                continue;
            }
            // SAFETY: Resolving documented C ABI symbols from `rnnoise.h`.
            unsafe {
                let get_frame_size_ptr = libc::dlsym(handle, c"rnnoise_get_frame_size".as_ptr());
                let create_ptr = libc::dlsym(handle, c"rnnoise_create".as_ptr());
                let destroy_ptr = libc::dlsym(handle, c"rnnoise_destroy".as_ptr());
                let process_ptr = libc::dlsym(handle, c"rnnoise_process_frame".as_ptr());
                if !get_frame_size_ptr.is_null()
                    && !create_ptr.is_null()
                    && !destroy_ptr.is_null()
                    && !process_ptr.is_null()
                {
                    let get_frame_size = std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn() -> c_int,
                    >(get_frame_size_ptr);
                    let frame_size = get_frame_size();
                    if frame_size > 0 && frame_size <= 4096 {
                        return Some(RnnoiseLib {
                            frame_size: frame_size as usize,
                            create: std::mem::transmute::<
                                *mut c_void,
                                unsafe extern "C" fn(*mut c_void) -> *mut c_void,
                            >(create_ptr),
                            destroy: std::mem::transmute::<
                                *mut c_void,
                                unsafe extern "C" fn(*mut c_void),
                            >(destroy_ptr),
                            process_frame: std::mem::transmute::<
                                *mut c_void,
                                unsafe extern "C" fn(*mut c_void, *mut f32, *const f32) -> f32,
                            >(process_ptr),
                        });
                    }
                }
                libc::dlclose(handle);
            }
        }
        None
    })
    .as_ref()
}

/// Returns `true` when Xiph's `librnnoise.so.0` neural speech denoiser is available on this host.
pub fn rnnoise_available() -> bool {
    load_rnnoise_lib().is_some()
}

/// Stereo 48 kHz RNNoise processor with constant 10 ms (`480`-sample) FIFO framing so arbitrary
/// GStreamer buffer sizes are denoised seamlessly with zero clicks or dropouts.
struct RnnoiseStereo {
    lib: &'static RnnoiseLib,
    states: [*mut c_void; 2],
    in_fifo: [VecDeque<f32>; 2],
    out_fifo: [VecDeque<f32>; 2],
    in_frame: Vec<f32>,
    out_frame: Vec<f32>,
}

// SAFETY: `DenoiseState*` pointers are owned exclusively by this `RnnoiseStereo` instance and
// never aliased across threads.
unsafe impl Send for RnnoiseStereo {}

impl RnnoiseStereo {
    fn try_new() -> Option<Self> {
        let lib = load_rnnoise_lib()?;
        // SAFETY: Passing NULL requests RNNoise's built-in default speech model.
        let s0 = unsafe { (lib.create)(ptr::null_mut()) };
        let s1 = unsafe { (lib.create)(ptr::null_mut()) };
        if s0.is_null() || s1.is_null() {
            unsafe {
                if !s0.is_null() {
                    (lib.destroy)(s0);
                }
                if !s1.is_null() {
                    (lib.destroy)(s1);
                }
            }
            return None;
        }
        let n = lib.frame_size;
        let mut out0 = VecDeque::with_capacity(n * 4);
        let mut out1 = VecDeque::with_capacity(n * 4);
        out0.resize(n, 0.0);
        out1.resize(n, 0.0);
        Some(Self {
            lib,
            states: [s0, s1],
            in_fifo: [
                VecDeque::with_capacity(n * 4),
                VecDeque::with_capacity(n * 4),
            ],
            out_fifo: [out0, out1],
            in_frame: vec![0.0; n],
            out_frame: vec![0.0; n],
        })
    }

    fn reset(&mut self) {
        let n = self.lib.frame_size;
        for ch in 0..2 {
            self.in_fifo[ch].clear();
            self.out_fifo[ch].clear();
            self.out_fifo[ch].resize(n, 0.0);
        }
    }

    fn process_interleaved(&mut self, samples: &mut [f32], channels: usize, wet: f32) {
        let n = self.lib.frame_size;
        let wet = wet.clamp(0.0, 1.0);
        let dry = 1.0 - wet;

        for frame in samples.chunks_exact_mut(channels) {
            for ch in 0..channels.min(2) {
                let dry_sample = frame[ch];
                // RNNoise expects float samples scaled to 16-bit PCM range (-32768..+32767)
                self.in_fifo[ch].push_back(dry_sample * 32_768.0);
                if self.in_fifo[ch].len() >= n {
                    for slot in &mut self.in_frame {
                        *slot = self.in_fifo[ch].pop_front().unwrap_or(0.0);
                    }
                    // SAFETY: Both slices have length `self.lib.frame_size` and state is valid.
                    unsafe {
                        let _vad = (self.lib.process_frame)(
                            self.states[ch],
                            self.out_frame.as_mut_ptr(),
                            self.in_frame.as_ptr(),
                        );
                    }
                    for &s in &self.out_frame {
                        self.out_fifo[ch].push_back((s / 32_768.0).clamp(-1.0, 1.0));
                    }
                }
                let denoised = self.out_fifo[ch].pop_front().unwrap_or(dry_sample);
                frame[ch] = dry_sample * dry + denoised * wet;
            }
        }
    }
}

impl Drop for RnnoiseStereo {
    fn drop(&mut self) {
        for st in self.states {
            if !st.is_null() {
                // SAFETY: Each pointer was allocated by `(self.lib.create)(NULL)`.
                unsafe { (self.lib.destroy)(st) };
            }
        }
    }
}

/// Lock-free shared noise-filter parameters so UI slider changes take effect immediately on the
/// live audio thread without restarting the GStreamer pipeline.
#[derive(Debug)]
pub struct SharedNoiseFilterParams {
    enabled: AtomicBool,
    threshold_db: AtomicI32,
    highpass_hz: AtomicU32,
    ratio: AtomicU32,
}

impl SharedNoiseFilterParams {
    pub fn new(filter: MicNoiseFilter) -> Arc<Self> {
        Arc::new(Self {
            enabled: AtomicBool::new(filter.enabled),
            threshold_db: AtomicI32::new(filter.threshold_db),
            highpass_hz: AtomicU32::new(filter.highpass_hz),
            ratio: AtomicU32::new(filter.ratio),
        })
    }

    pub fn update(&self, filter: MicNoiseFilter) {
        self.enabled.store(filter.enabled, Ordering::Relaxed);
        self.threshold_db
            .store(filter.threshold_db, Ordering::Relaxed);
        self.highpass_hz
            .store(filter.highpass_hz, Ordering::Relaxed);
        self.ratio.store(filter.ratio, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> MicNoiseFilter {
        MicNoiseFilter {
            enabled: self.enabled.load(Ordering::Relaxed),
            threshold_db: self.threshold_db.load(Ordering::Relaxed),
            highpass_hz: self.highpass_hz.load(Ordering::Relaxed),
            ratio: self.ratio.load(Ordering::Relaxed),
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

/// Real-time stereo microphone processor: Butterworth HPF + RNNoise AI + hysteresis noise gate.
pub struct AudioNoiseGate {
    sample_rate: f32,
    hpf: BiquadHighPass,
    rnnoise: Option<RnnoiseStereo>,
    /// Running smoothed peak envelope of the signal.
    envelope: f32,
    /// Smoothed linear gain currently applied to output (`floor_gain ..= 1.0`).
    gain: f32,
    /// Whether the gate is currently latched open (for hysteresis).
    gate_open: bool,
    /// Remaining hold samples before release begins after signal falls below close threshold.
    hold_remaining: u32,
    was_enabled: bool,
}

impl AudioNoiseGate {
    pub fn new(sample_rate: u32) -> Self {
        let sr = (sample_rate.max(8000)) as f32;
        let rnnoise = if sample_rate == 48_000 {
            RnnoiseStereo::try_new()
        } else {
            None
        };
        Self {
            sample_rate: sr,
            hpf: BiquadHighPass::new(sr, 85.0),
            rnnoise,
            envelope: 0.0,
            gain: 1.0,
            gate_open: false,
            hold_remaining: 0,
            was_enabled: false,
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
        if !cfg.enabled {
            if self.was_enabled {
                self.hpf.reset();
                if let Some(rn) = &mut self.rnnoise {
                    rn.reset();
                }
                self.envelope = 0.0;
                self.gain = 1.0;
                self.gate_open = false;
                self.hold_remaining = 0;
                self.was_enabled = false;
            }
            return;
        }
        self.was_enabled = true;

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

        // 2. Neural speech denoising (RNNoise) — strips background noise *during* active speech!
        let has_rnnoise = self.rnnoise.is_some();
        if let Some(rn) = &mut self.rnnoise {
            let wet = match cfg.ratio {
                0..=4 => 0.78, // Gentle: natural room ambience retained slightly
                5..=8 => 1.00, // Balanced: full OBS-identical RNNoise suppression
                _ => 1.00,     // Strong: full RNNoise + deeper gate floor
            };
            rn.process_interleaved(samples, channels, wet);
        }

        // 3. Smooth hysteresis envelope gate for residual noise below threshold between phrases.
        // If threshold is set all the way to -60 dB and RNNoise is active, bypass gating entirely.
        if has_rnnoise && cfg.threshold_db <= -60 {
            return;
        }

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

#[inline]
fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

#[inline]
fn coeff_for_ms(sample_rate: f32, ms: f32) -> f32 {
    (-1.0 / (sample_rate * (ms * 0.001).max(0.0001))).exp()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rnnoise_and_gate_suppress_stationary_noise_while_keeping_voice_clean() {
        let sr = 48_000u32;
        let mut gate = AudioNoiseGate::new(sr);
        let cfg = MicNoiseFilter {
            enabled: true,
            threshold_db: -42,
            highpass_hz: 85,
            ratio: 6,
        };

        // 1. Feed 0.6s of steady -26 dB broadband fan/hiss noise (well ABOVE -42 dB gate threshold!)
        // RNNoise must recognize it as non-speech noise and suppress it heavily.
        let mut noise = vec![0.0f32; (sr as usize) * 6 / 10 * 2];
        let noise_amp = db_to_linear(-26.0);
        let mut rng: u32 = 0x1234_5678;
        for s in &mut noise {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let r = ((rng >> 9) as f32 / (1u32 << 23) as f32) * 2.0 - 1.0;
            *s = r * noise_amp;
        }
        gate.process_interleaved(&mut noise, 2, cfg);

        let tail = &noise[noise.len() - 9600..];
        let tail_rms = (tail.iter().map(|x| x * x).sum::<f32>() / tail.len() as f32).sqrt();
        let tail_db = 20.0 * tail_rms.max(1e-9).log10();

        if rnnoise_available() {
            assert!(
                tail_db < -45.0,
                "expected RNNoise to suppress -26 dB stationary noise below -45 dB, got {tail_db:.1} dB"
            );
        }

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
}
