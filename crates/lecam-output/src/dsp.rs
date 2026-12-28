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

/// Real-time stereo microphone processor: Butterworth HPF + bundled RNNoise AI + hysteresis gate.
pub struct AudioNoiseGate {
    sample_rate: f32,
    hpf: BiquadHighPass,
    #[cfg(feature = "bundled-rnnoise")]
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
                #[cfg(feature = "bundled-rnnoise")]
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

        // 2. Neural speech denoising (pure-Rust RNNoise + gentle neural VAD grace period) — strips
        // background noise during speech and smoothly silences stationary fan/room hiss between phrases.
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
}
