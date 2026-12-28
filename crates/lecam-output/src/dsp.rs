//! Studio-grade real-time microphone DSP:
//! - 2nd-order Butterworth high-pass filter (removes AC hum, laptop fan rumble, desk bumps)
//! - Smooth peak/RMS envelope-following noise gate with hysteresis, attack, hold, and release
//!
//! Unlike sample-by-sample waveshapers (which chop zero-crossings and cause audible buzzing on
//! speech), this gate tracks the signal envelope smoothly so human voice passes through with
//! virtually zero distortion while steady background noise below threshold fades cleanly down.

use std::{
    f32::consts::PI,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering},
    },
};

use crate::recorder::MicNoiseFilter;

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

/// Real-time stereo microphone processor: Butterworth HPF + hysteresis envelope noise gate.
pub struct AudioNoiseGate {
    sample_rate: f32,
    hpf: BiquadHighPass,
    /// Running smoothed RMS/peak envelope of the signal.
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
        Self {
            sample_rate: sr,
            hpf: BiquadHighPass::new(sr, 85.0),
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
                self.envelope = 0.0;
                self.gain = 1.0;
                self.gate_open = false;
                self.hold_remaining = 0;
                self.was_enabled = false;
            }
            return;
        }
        self.was_enabled = true;

        let use_hpf = cfg.highpass_hz >= 20;
        if use_hpf {
            self.hpf.set_cutoff(cfg.highpass_hz as f32);
        }

        // Open threshold from user dBFS slider; close threshold 4 dB lower for smooth hysteresis
        let open_db = (cfg.threshold_db.clamp(-60, -6)) as f32;
        let open_thresh = db_to_linear(open_db);
        let close_thresh = db_to_linear(open_db - 4.0);

        // Floor attenuation mapped smoothly from strength ratio (`3` gentle = -14 dB, `6` balanced = -26 dB, `12` strong = -44 dB)
        let floor_db = match cfg.ratio {
            0..=4 => -14.0,
            5..=8 => -26.0,
            _ => -44.0,
        };
        let floor_gain = db_to_linear(floor_db);

        // Time constants (in seconds) chosen for clean natural voice without clicks or buzzing:
        // - Envelope follower: 3 ms attack, 35 ms decay (tracks syllable energy, never 200+ Hz zero crossings)
        // - Gain smoothing: 6 ms attack (crisp consonants, zero click), 180 ms release (natural tail)
        // - Hold time: 130 ms (keeps gate open smoothly between syllables)
        let env_attack = coeff_for_ms(self.sample_rate, 3.0);
        let env_decay = coeff_for_ms(self.sample_rate, 35.0);
        let gain_attack = coeff_for_ms(self.sample_rate, 6.0);
        let gain_release = coeff_for_ms(self.sample_rate, 180.0);
        let hold_samples = (self.sample_rate * 0.130) as u32;

        for frame in samples.chunks_exact_mut(channels) {
            // 1. High-pass filter first so low-frequency rumble doesn't falsely trigger the gate
            let mut peak = 0.0f32;
            for (ch, sample) in frame.iter_mut().enumerate() {
                let mut x = *sample;
                if !x.is_finite() {
                    x = 0.0;
                }
                if use_hpf && ch < 2 {
                    x = self.hpf.process_sample(ch, x);
                }
                *sample = x;
                peak = peak.max(x.abs());
            }

            // 2. Smooth envelope follower (prevents zero-crossing chatter / buzzing!)
            let env_coeff = if peak > self.envelope {
                env_attack
            } else {
                env_decay
            };
            self.envelope = env_coeff * self.envelope + (1.0 - env_coeff) * peak;

            // 3. Hysteresis + Hold state machine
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

            // 4. Smooth gain ramp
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
    fn voice_tone_passes_without_buzz_and_quiet_noise_is_attenuated() {
        let sr = 48_000u32;
        let mut gate = AudioNoiseGate::new(sr);
        let cfg = MicNoiseFilter {
            enabled: true,
            threshold_db: -35,
            highpass_hz: 85,
            ratio: 6,
        };

        // 1. Feed 0.5s of quiet -50 dB noise floor (pseudorandom deterministic)
        let mut noise = vec![0.0f32; sr as usize]; // 0.5s stereo
        let amp = db_to_linear(-50.0);
        let mut state: u32 = 0x1234_5678;
        for s in &mut noise {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let r = ((state >> 9) as f32 / (1u32 << 23) as f32) * 2.0 - 1.0;
            *s = r * amp;
        }
        gate.process_interleaved(&mut noise, 2, cfg);

        // Measure tail RMS after gate has released (last 0.1s)
        let tail = &noise[noise.len() - 9600..];
        let tail_rms = (tail.iter().map(|x| x * x).sum::<f32>() / tail.len() as f32).sqrt();
        let tail_db = 20.0 * tail_rms.max(1e-9).log10();
        assert!(
            tail_db < -68.0,
            "expected -50 dB noise floor to be attenuated below -68 dB, got {tail_db:.1} dB"
        );

        // 2. Feed 0.5s of clean 440 Hz vocal tone at -14 dB and verify ZERO crossover distortion
        let voice_amp = db_to_linear(-14.0);
        let n_frames = (sr / 2) as usize;
        let mut voice = vec![0.0f32; n_frames * 2];
        for i in 0..n_frames {
            let v = (2.0 * PI * 440.0 * i as f32 / sr as f32).sin() * voice_amp;
            voice[i * 2] = v;
            voice[i * 2 + 1] = v;
        }
        gate.process_interleaved(&mut voice, 2, cfg);

        // Measure steady-state gain & smoothness over the last 0.2s (after 6 ms attack + HPF settle)
        let steady_start = (sr as usize * 3 / 10) * 2;
        let mut max_err = 0.0f32;
        let mut energy = 0.0f32;
        let steady_frames = n_frames - (steady_start / 2);
        // Check pure sinusoidal energy vs fundamental at 440 Hz (THD check)
        let mut cos_sum = 0.0f64;
        let mut sin_sum = 0.0f64;
        for i in (steady_start / 2)..n_frames {
            let y = voice[i * 2] as f64;
            let phase = 2.0 * std::f64::consts::PI * 440.0 * i as f64 / sr as f64;
            cos_sum += y * phase.cos();
            sin_sum += y * phase.sin();
            energy += (y * y) as f32;
        }
        let fund_amp = 2.0 * (cos_sum * cos_sum + sin_sum * sin_sum).sqrt() / steady_frames as f64;
        let total_rms = (energy / steady_frames as f32).sqrt();
        let fund_rms = (fund_amp / std::f64::consts::SQRT_2) as f32;
        let harmonic_rms = (total_rms * total_rms - fund_rms * fund_rms)
            .max(0.0)
            .sqrt();
        let thd = harmonic_rms / fund_rms.max(1e-9);
        max_err = max_err.max((fund_amp as f32 - voice_amp).abs() / voice_amp);

        assert!(
            thd < 0.01,
            "voice tone had excessive harmonic distortion / buzzing (THD = {:.4})",
            thd
        );
        assert!(
            max_err < 0.05,
            "voice amplitude drifted unexpectedly (err = {:.4})",
            max_err
        );
    }
}
