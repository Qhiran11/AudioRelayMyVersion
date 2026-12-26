//! Lightweight real-time DSP utilities for long-term hardware protection and drift immunity.
//!
//! 1. [`SoftLimiter`]: Protects the Realme 5i mono speaker from clipping/distortion spikes.
//! 2. [`DriftResampler`]: Smooth ±0.15% fractional stereo resampler eliminating clock drift over hours.
//! 3. [`SilenceDetector`]: DTX detector that pauses network packets after 2 seconds of silence.

/// Smooth lookahead-free stereo soft limiter.
///
/// Signals below `threshold` (~ -1.4 dBFS) pass through completely bit-transparent.
/// Peaks above `threshold` are smoothly compressed below `0.98` to protect phone speakers.
#[derive(Debug, Clone)]
pub struct SoftLimiter {
    threshold: f32,
    gain: f32,
    release_coeff: f32,
    enabled: bool,
}

impl SoftLimiter {
    pub fn new(sample_rate: u32) -> Self {
        // ~60 ms smooth release
        let release_coeff = (-1.0_f32 / (0.060 * sample_rate as f32)).exp();
        Self {
            threshold: 0.85,
            gain: 1.0,
            release_coeff,
            enabled: true,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.gain = 1.0;
        }
    }

    /// Process interleaved stereo `f32` samples in-place with zero allocations.
    #[inline]
    pub fn process_stereo_in_place(&mut self, samples: &mut [f32]) {
        if !self.enabled {
            return;
        }
        for frame in samples.chunks_exact_mut(2) {
            let peak = frame[0].abs().max(frame[1].abs());
            let target_gain = if peak > self.threshold {
                // Soft rational knee that asymptotically approaches 0.98
                let over = peak - self.threshold;
                let knee = 0.13;
                let compressed = self.threshold + (knee * over) / (knee + over);
                compressed / peak
            } else {
                1.0
            };

            if target_gain < self.gain {
                // Fast attack to catch sudden transients
                self.gain = target_gain;
            } else {
                // Smooth release to prevent pumping artifacts
                self.gain = self.release_coeff * self.gain + (1.0 - self.release_coeff) * target_gain;
            }

            frame[0] = (frame[0] * self.gain).clamp(-0.99, 0.99);
            frame[1] = (frame[1] * self.gain).clamp(-0.99, 0.99);
        }
    }
}

/// Fractional linear stereo resampler for inaudible clock-drift compensation (±0.15%).
#[derive(Debug, Clone)]
pub struct DriftResampler {
    prev_l: f32,
    prev_r: f32,
    phase: f64,
    has_prev: bool,
}

impl Default for DriftResampler {
    fn default() -> Self {
        Self::new()
    }
}

impl DriftResampler {
    pub fn new() -> Self {
        Self {
            prev_l: 0.0,
            prev_r: 0.0,
            phase: 0.0,
            has_prev: false,
        }
    }

    pub fn reset(&mut self) {
        self.prev_l = 0.0;
        self.prev_r = 0.0;
        self.phase = 0.0;
        self.has_prev = false;
    }

    /// Resample interleaved stereo `input` at `ratio` (`> 1.0` produces slightly fewer output frames
    /// to drain a growing jitter buffer; `< 1.0` produces slightly more frames to let buffer refill).
    ///
    /// Returns the number of interleaved `f32` samples written to `output`.
    pub fn process_stereo(&mut self, input: &[f32], ratio: f32, output: &mut [f32]) -> usize {
        let in_frames = input.len() / 2;
        if in_frames == 0 {
            return 0;
        }

        // Fast bypass when clock is locked (ratio == 1.0 and phase == 0.0)
        if (ratio - 1.0).abs() < 1e-6 && self.phase.abs() < 1e-6 {
            let copy_len = input.len().min(output.len());
            output[..copy_len].copy_from_slice(&input[..copy_len]);
            self.prev_l = input[(in_frames - 1) * 2];
            self.prev_r = input[(in_frames - 1) * 2 + 1];
            self.has_prev = true;
            return copy_len;
        }

        let step = (ratio as f64).clamp(0.995, 1.005);
        let max_out_frames = output.len() / 2;
        let mut out_idx = 0usize;

        while out_idx < max_out_frames {
            let idx_floor = self.phase.floor() as isize;
            if idx_floor >= (in_frames as isize) - 1 {
                break;
            }
            let frac = (self.phase - (idx_floor as f64)) as f32;

            let (l0, r0) = if idx_floor < 0 {
                if self.has_prev {
                    (self.prev_l, self.prev_r)
                } else {
                    (input[0], input[1])
                }
            } else {
                let i = idx_floor as usize * 2;
                (input[i], input[i + 1])
            };

            let i1 = ((idx_floor + 1).max(0) as usize).min(in_frames - 1) * 2;
            let (l1, r1) = (input[i1], input[i1 + 1]);

            output[out_idx * 2] = l0 + (l1 - l0) * frac;
            output[out_idx * 2 + 1] = r0 + (r1 - r0) * frac;
            out_idx += 1;
            self.phase += step;
        }

        self.phase -= in_frames as f64;
        self.prev_l = input[(in_frames - 1) * 2];
        self.prev_r = input[(in_frames - 1) * 2 + 1];
        self.has_prev = true;

        out_idx * 2
    }
}

/// Discontinuous Transmission (DTX) silence detector to conserve battery & Wi-Fi airtime.
#[derive(Debug, Clone)]
pub struct SilenceDetector {
    rms_threshold: f32,
    hold_frames: u32,
    silent_streak: u32,
}

impl SilenceDetector {
    /// Create a detector that enters DTX sleep after `hold_frames` consecutive silent frames
    /// (e.g., 200 frames @ 10 ms = 2.0 seconds).
    pub fn new(hold_frames: u32) -> Self {
        Self {
            rms_threshold: 0.0003, // ~ -70 dBFS
            hold_frames,
            silent_streak: 0,
        }
    }

    /// Analyze a stereo `f32` frame. Returns `true` when the stream is in DTX silence sleep.
    #[inline]
    pub fn is_silent_frame(&mut self, samples: &[f32]) -> bool {
        if samples.is_empty() {
            return true;
        }
        let mut sum_sq = 0.0f32;
        for &s in samples {
            sum_sq += s * s;
        }
        let rms = (sum_sq / samples.len() as f32).sqrt();
        if rms < self.rms_threshold {
            self.silent_streak = self.silent_streak.saturating_add(1);
            self.silent_streak > self.hold_frames
        } else {
            self.silent_streak = 0;
            false
        }
    }

    pub fn reset(&mut self) {
        self.silent_streak = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_limiter_protects_peaks_and_preserves_quiet_signal() {
        let mut lim = SoftLimiter::new(48_000);
        let mut quiet = [0.2f32, -0.3, 0.4, -0.4];
        let orig = quiet;
        lim.process_stereo_in_place(&mut quiet);
        assert_eq!(quiet, orig);

        let mut hot = [2.5f32, -3.0, 1.8, -2.0];
        lim.process_stereo_in_place(&mut hot);
        for s in hot {
            assert!(s.abs() < 0.99, "peak leaked past limiter: {s}");
        }
    }

    #[test]
    fn silence_detector_triggers_after_hold_and_wakes_instantly() {
        let mut det = SilenceDetector::new(3);
        let silent = [0.0f32; 96];
        assert!(!det.is_silent_frame(&silent));
        assert!(!det.is_silent_frame(&silent));
        assert!(!det.is_silent_frame(&silent));
        assert!(det.is_silent_frame(&silent)); // 4th frame enters DTX

        let active = [0.1f32; 96];
        assert!(!det.is_silent_frame(&active)); // wakes immediately
    }

    #[test]
    fn drift_resampler_adjusts_sample_count_smoothly() {
        let mut r = DriftResampler::new();
        let input: Vec<f32> = (0..960).map(|i| (i as f32 * 0.01).sin()).collect();
        let mut out = vec![0.0f32; 1024];
        let written = r.process_stereo(&input, 1.001, &mut out);
        assert!(written > 940 && written <= 960);
    }
}
