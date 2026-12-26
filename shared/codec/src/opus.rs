//! Pure-Rust Opus codec wrapper backed by `rusty-opus` (RFC 6716 / RFC 8251).
//!
//! Zero C/FFI dependencies; automatically uses AVX2/SSE2 on Windows x86_64 and
//! ARM NEON SIMD on Realme 5i (`aarch64-linux-android`).

use rusty_opus::{Application, Bandwidth, OpusDecoder, OpusEncoder};

use crate::CodecError;

pub struct OpusStreamEncoder {
    inner: OpusEncoder,
    channels: usize,
}

impl OpusStreamEncoder {
    pub fn new(
        sample_rate: i32,
        channels: usize,
        bitrate_bps: i32,
        complexity: i32,
    ) -> Result<Self, CodecError> {
        // RestrictedLowDelay uses CELT-only for minimal algorithmic delay (2.5ms lookahead)
        // while keeping crisp stereo music + speech fidelity at 96-128 kbps.
        let mut enc = OpusEncoder::new(sample_rate, channels, Application::RestrictedLowDelay)
            .map_err(|e| CodecError::Opus(format!("{e:?}")))?;
        enc.bitrate_bps = bitrate_bps.clamp(32_000, 256_000);
        enc.complexity = complexity.clamp(1, 10);
        enc.use_cbr = false;
        enc.use_inband_fec = true;
        enc.packet_loss_perc = 5;
        enc.max_bandwidth = Bandwidth::Fullband;
        Ok(Self {
            inner: enc,
            channels,
        })
    }

    pub fn encode(
        &mut self,
        pcm_f32: &[f32],
        frame_samples: usize,
        out: &mut [u8],
    ) -> Result<usize, CodecError> {
        let needed = frame_samples * self.channels;
        if pcm_f32.len() < needed {
            return Err(CodecError::BufferTooSmall);
        }
        self.inner
            .encode(&pcm_f32[..needed], frame_samples, out)
            .map_err(|e| CodecError::Opus(format!("{e:?}")))
    }
}

pub struct OpusStreamDecoder {
    inner: OpusDecoder,
    channels: usize,
}

impl OpusStreamDecoder {
    pub fn new(sample_rate: i32, channels: usize) -> Result<Self, CodecError> {
        let dec = OpusDecoder::new(sample_rate, channels)
            .map_err(|e| CodecError::Opus(format!("{e:?}")))?;
        Ok(Self {
            inner: dec,
            channels,
        })
    }

    pub fn decode(
        &mut self,
        packet: &[u8],
        frame_samples: usize,
        out_f32: &mut [f32],
    ) -> Result<usize, CodecError> {
        let decoded_per_ch = self
            .inner
            .decode(packet, frame_samples, out_f32)
            .map_err(|e| CodecError::Opus(format!("{e:?}")))?;
        Ok(decoded_per_ch * self.channels)
    }

    pub fn decode_plc(
        &mut self,
        frame_samples: usize,
        out_f32: &mut [f32],
    ) -> Result<usize, CodecError> {
        // Empty slice invokes RFC 6716 Packet Loss Concealment (PLC)
        let decoded_per_ch = self
            .inner
            .decode(&[], frame_samples, out_f32)
            .map_err(|e| CodecError::Opus(format!("{e:?}")))?;
        Ok(decoded_per_ch * self.channels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_10ms_stereo_encode_decode_and_plc() {
        let frame = 480usize; // 10 ms @ 48 kHz
        let mut enc = OpusStreamEncoder::new(48_000, 2, 128_000, 5).unwrap();
        let mut dec = OpusStreamDecoder::new(48_000, 2).unwrap();

        // Generate 440 Hz stereo sine wave
        let mut pcm = vec![0.0f32; frame * 2];
        for i in 0..frame {
            let v = (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / 48_000.0).sin() * 0.5;
            pcm[i * 2] = v;
            pcm[i * 2 + 1] = v;
        }

        let mut pkt = [0u8; 1500];
        let pkt_len = enc.encode(&pcm, frame, &mut pkt).unwrap();
        assert!(pkt_len > 10 && pkt_len < 400, "unexpected Opus 10ms len: {pkt_len}");

        let mut out = vec![0.0f32; frame * 2];
        let decoded = dec.decode(&pkt[..pkt_len], frame, &mut out).unwrap();
        assert_eq!(decoded, frame * 2);

        // Verify PLC produces valid non-NaN audio without panicking
        let plc = dec.decode_plc(frame, &mut out).unwrap();
        assert_eq!(plc, frame * 2);
        assert!(out.iter().all(|s| s.is_finite()));
    }
}
