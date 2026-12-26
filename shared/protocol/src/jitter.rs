//! Zero-allocation Adaptive Jitter Buffer tailored for both USB RNDIS (~10 ms)
//! and congested 2.4 GHz Wi-Fi (~20-60 ms) on Android 10.
//!
//! Handles packet reordering, late packet drops, dynamic target depth adaptation,
//! and outputs a smooth clock-drift playback ratio to prevent buffer drift over long sessions.

use serde::{Deserialize, Serialize};

use crate::packet::{CodecId, TransportKind, MAX_AUDIO_PAYLOAD};

/// Power-of-two slot capacity (64 frames = 320 ms @ 5ms USB or 640 ms @ 10ms Wi-Fi).
const SLOT_COUNT: usize = 64;
const SLOT_MASK: usize = SLOT_COUNT - 1;

#[derive(Clone)]
struct Slot {
    occupied: bool,
    seq: u32,
    codec: CodecId,
    frame_samples: u16,
    len: usize,
    data: [u8; MAX_AUDIO_PAYLOAD],
}

impl Default for Slot {
    fn default() -> Self {
        Self {
            occupied: false,
            seq: 0,
            codec: CodecId::Silence,
            frame_samples: 0,
            len: 0,
            data: [0u8; MAX_AUDIO_PAYLOAD],
        }
    }
}

/// Result of popping the next frame for playback.
pub enum PopOutcome<'a> {
    /// Normal audio or DTX silence frame ready for decoding.
    Frame {
        seq: u32,
        codec: CodecId,
        frame_samples: u16,
        payload: &'a [u8],
    },
    /// Packet did not arrive in time — trigger Opus PLC or smooth fade-out.
    MissingPlc,
    /// Buffer is still priming after connect/reset — output silence.
    Priming,
}

/// Live telemetry snapshot exposed to UI and keepalive telemetry.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct JitterSnapshot {
    pub buffered_frames: u32,
    pub buffer_ms: u16,
    pub target_ms: u16,
    pub jitter_ms: f32,
    pub packets_received: u64,
    pub packets_lost: u64,
    pub underruns: u64,
    pub overruns: u64,
    pub drift_ratio: f32,
}

/// Adaptive jitter buffer with zero heap allocations after construction.
pub struct AdaptiveJitterBuffer {
    slots: Vec<Slot>,
    initialized: bool,
    primed: bool,
    next_play_seq: u32,
    buffered_count: usize,
    frame_duration_ms: f32,
    transport: TransportKind,

    // Adaptive depth bounds (in frames)
    target_frames: f32,
    min_frames: f32,
    max_frames: f32,
    clean_pops_streak: u32,

    // Inter-arrival jitter estimator (RFC 3550 style EWMA in microseconds)
    last_arrival_us: u64,
    last_arrival_seq: u32,
    jitter_us: f32,

    // Telemetry
    packets_received: u64,
    packets_lost: u64,
    underruns: u64,
    overruns: u64,
    consecutive_misses: u32,
}

impl AdaptiveJitterBuffer {
    pub fn new(transport: TransportKind, frame_samples: u16, sample_rate: u32) -> Self {
        let frame_duration_ms = (frame_samples as f32 / sample_rate as f32) * 1000.0;
        let (target_ms, min_ms, max_ms) = Self::bounds_for_transport(transport);
        Self {
            slots: vec![Slot::default(); SLOT_COUNT],
            initialized: false,
            primed: false,
            next_play_seq: 0,
            buffered_count: 0,
            frame_duration_ms: frame_duration_ms.max(2.5),
            transport,
            target_frames: (target_ms / frame_duration_ms).clamp(1.0, 24.0),
            min_frames: (min_ms / frame_duration_ms).clamp(1.0, 12.0),
            max_frames: (max_ms / frame_duration_ms).clamp(4.0, 40.0),
            clean_pops_streak: 0,
            last_arrival_us: 0,
            last_arrival_seq: 0,
            jitter_us: 0.0,
            packets_received: 0,
            packets_lost: 0,
            underruns: 0,
            overruns: 0,
            consecutive_misses: 0,
        }
    }

    fn bounds_for_transport(transport: TransportKind) -> (f32, f32, f32) {
        match transport {
            // USB RNDIS: ultra-tight 10ms target (5ms floor, 40ms max)
            TransportKind::UsbRndis => (10.0, 5.0, 40.0),
            // Wi-Fi 2.4 GHz (Realme 5i): 28ms initial target (15ms floor, 120ms max)
            TransportKind::WifiLan => (28.0, 15.0, 120.0),
        }
    }

    /// Reconfigure buffer bounds cleanly upon seamless transport handover or frame-size change.
    pub fn reconfigure(&mut self, transport: TransportKind, frame_samples: u16, sample_rate: u32) {
        self.transport = transport;
        self.frame_duration_ms = ((frame_samples as f32 / sample_rate as f32) * 1000.0).max(2.5);
        let (target_ms, min_ms, max_ms) = Self::bounds_for_transport(transport);
        self.min_frames = (min_ms / self.frame_duration_ms).clamp(1.0, 12.0);
        self.max_frames = (max_ms / self.frame_duration_ms).clamp(4.0, 40.0);
        self.target_frames = (target_ms / self.frame_duration_ms).clamp(self.min_frames, self.max_frames);
        self.reset();
    }

    /// Manually override target latency in milliseconds (from user slider in Android UI).
    pub fn set_manual_min_ms(&mut self, min_ms: f32) {
        let clamped = min_ms.clamp(5.0, 100.0);
        self.min_frames = (clamped / self.frame_duration_ms).clamp(1.0, 30.0);
        if self.target_frames < self.min_frames {
            self.target_frames = self.min_frames;
        }
    }

    /// Clear all slots and re-prime cleanly (e.g., on stream discontinuity or wake).
    pub fn reset(&mut self) {
        for slot in &mut self.slots {
            slot.occupied = false;
        }
        self.initialized = false;
        self.primed = false;
        self.buffered_count = 0;
        self.consecutive_misses = 0;
        self.clean_pops_streak = 0;
        self.last_arrival_us = 0;
    }

    /// Insert a received audio packet into the jitter buffer.
    pub fn push(
        &mut self,
        seq: u32,
        codec: CodecId,
        frame_samples: u16,
        payload: &[u8],
        arrival_us: u64,
    ) {
        if payload.len() > MAX_AUDIO_PAYLOAD {
            return;
        }

        self.packets_received += 1;

        // Update inter-arrival jitter estimate
        if self.last_arrival_us != 0 {
            let seq_diff = seq.wrapping_sub(self.last_arrival_seq) as i32;
            if seq_diff > 0 && seq_diff < 16 {
                let expected_us = (seq_diff as f32) * self.frame_duration_ms * 1000.0;
                let actual_us = arrival_us.saturating_sub(self.last_arrival_us) as f32;
                let delta = (actual_us - expected_us).abs();
                self.jitter_us += (delta - self.jitter_us) / 16.0;
            }
        }
        self.last_arrival_us = arrival_us;
        self.last_arrival_seq = seq;

        if !self.initialized {
            self.initialized = true;
            self.next_play_seq = seq;
        }

        let rel = seq.wrapping_sub(self.next_play_seq) as i32;

        // Drop packets that arrived too late (already played)
        if rel < 0 {
            return;
        }

        // Massive forward jump (sender restarted or long network outage) -> resync immediately
        if rel >= (SLOT_COUNT as i32) {
            self.reset();
            self.initialized = true;
            self.next_play_seq = seq;
        }

        let idx = (seq as usize) & SLOT_MASK;
        let slot = &mut self.slots[idx];
        if !slot.occupied {
            self.buffered_count += 1;
        }
        slot.occupied = true;
        slot.seq = seq;
        slot.codec = codec;
        slot.frame_samples = frame_samples;
        slot.len = payload.len();
        slot.data[..payload.len()].copy_from_slice(payload);

        // If buffer grows way past target + safety margin, drop oldest frame(s) to cap latency
        let hard_cap = (self.target_frames.ceil() as usize + 6).min(SLOT_COUNT - 4);
        while self.buffered_count > hard_cap {
            let old_idx = (self.next_play_seq as usize) & SLOT_MASK;
            if self.slots[old_idx].occupied {
                self.slots[old_idx].occupied = false;
                self.buffered_count = self.buffered_count.saturating_sub(1);
                self.overruns += 1;
            }
            self.next_play_seq = self.next_play_seq.wrapping_add(1);
        }

        // Prime threshold reached -> begin steady playback
        if !self.primed && (self.buffered_count as f32) >= self.target_frames.ceil().max(1.0) {
            self.primed = true;
        }
    }

    /// Pop the next frame in sequence order for playback.
    pub fn pop(&mut self) -> PopOutcome<'_> {
        if !self.primed {
            return PopOutcome::Priming;
        }

        let idx = (self.next_play_seq as usize) & SLOT_MASK;
        if self.slots[idx].occupied && self.slots[idx].seq == self.next_play_seq {
            self.slots[idx].occupied = false;
            self.buffered_count = self.buffered_count.saturating_sub(1);
            self.next_play_seq = self.next_play_seq.wrapping_add(1);
            self.consecutive_misses = 0;
            self.clean_pops_streak += 1;

            // Gradually relax target latency downward after ~4 seconds of clean Wi-Fi delivery
            if self.clean_pops_streak >= 400 {
                self.clean_pops_streak = 0;
                let jitter_frames = (self.jitter_us / 1000.0) * 2.0 / self.frame_duration_ms;
                let ideal = jitter_frames.max(self.min_frames).min(self.max_frames);
                if self.target_frames > ideal {
                    self.target_frames = (self.target_frames - 0.5).max(ideal);
                }
            }

            let slot = &self.slots[idx];
            PopOutcome::Frame {
                seq: slot.seq,
                codec: slot.codec,
                frame_samples: slot.frame_samples,
                payload: &slot.data[..slot.len],
            }
        } else {
            // Packet missing -> advance sequence, trigger PLC, and adapt target slightly upward
            self.next_play_seq = self.next_play_seq.wrapping_add(1);
            self.packets_lost += 1;
            self.underruns += 1;
            self.clean_pops_streak = 0;
            self.consecutive_misses += 1;

            // Raise target depth modestly on underrun to absorb Wi-Fi jitter bursts
            self.target_frames = (self.target_frames + 1.0).min(self.max_frames);

            // If 10 consecutive frames (~100ms) are lost, re-prime cleanly when stream resumes
            if self.consecutive_misses >= 10 {
                self.primed = false;
                self.initialized = false;
                self.buffered_count = 0;
                for s in &mut self.slots {
                    s.occupied = false;
                }
            }

            PopOutcome::MissingPlc
        }
    }

    /// Compute micro-resampling ratio `[0.9985, 1.0015]` to cancel hardware clock drift
    /// without audible pitch shift over multi-hour sessions.
    pub fn drift_ratio(&self) -> f32 {
        if !self.primed {
            return 1.0;
        }
        let error_frames = (self.buffered_count as f32) - self.target_frames;
        // Deadband of ±1.0 frame avoids unnecessary resampling when buffer is right on target
        if error_frames.abs() < 1.0 {
            return 1.0;
        }
        // Positive error (too full) -> consume slightly faster (>1.0); negative (draining) -> slightly slower (<1.0)
        let adjustment = (error_frames * 0.00035).clamp(-0.0015, 0.0015);
        1.0 + adjustment
    }

    pub fn snapshot(&self) -> JitterSnapshot {
        JitterSnapshot {
            buffered_frames: self.buffered_count as u32,
            buffer_ms: (self.buffered_count as f32 * self.frame_duration_ms).round() as u16,
            target_ms: (self.target_frames * self.frame_duration_ms).round() as u16,
            jitter_ms: self.jitter_us / 1000.0,
            packets_received: self.packets_received,
            packets_lost: self.packets_lost,
            underruns: self.underruns,
            overruns: self.overruns,
            drift_ratio: self.drift_ratio(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorders_out_of_order_packets_and_adapts() {
        let mut jb = AdaptiveJitterBuffer::new(TransportKind::UsbRndis, 240, 48_000);
        // Push out of order: seq 1, 3, 2
        jb.push(1, CodecId::Pcm16, 240, &[1, 2, 3], 10_000);
        jb.push(3, CodecId::Pcm16, 240, &[7, 8, 9], 20_000);
        jb.push(2, CodecId::Pcm16, 240, &[4, 5, 6], 25_000);

        match jb.pop() {
            PopOutcome::Frame { seq, payload, .. } => {
                assert_eq!(seq, 1);
                assert_eq!(payload, &[1, 2, 3]);
            }
            _ => panic!("expected seq 1"),
        }
        match jb.pop() {
            PopOutcome::Frame { seq, payload, .. } => {
                assert_eq!(seq, 2);
                assert_eq!(payload, &[4, 5, 6]);
            }
            _ => panic!("expected seq 2"),
        }
        match jb.pop() {
            PopOutcome::Frame { seq, payload, .. } => {
                assert_eq!(seq, 3);
                assert_eq!(payload, &[7, 8, 9]);
            }
            _ => panic!("expected seq 3"),
        }
        // Next pop should trigger PLC
        assert!(matches!(jb.pop(), PopOutcome::MissingPlc));
        assert_eq!(jb.snapshot().packets_lost, 1);
    }
}
