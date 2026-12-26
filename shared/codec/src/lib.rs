//! Unified audio codec layer for SoundBridge.
//!
//! - **USB RNDIS Mode (`CodecId::Pcm16`)**: Zero-delay uncompressed 16-bit stereo PCM (5 ms frames).
//! - **Wi-Fi LAN Mode (`CodecId::Opus`)**: Pure-Rust RFC 6716 Opus via `rusty-opus` (10 ms frames,
//!   ultra-low-delay CELT/Hybrid, SIMD AVX2/NEON, native Packet Loss Concealment).

pub mod opus;
pub mod pcm;

use soundbridge_protocol::{CodecId, CHANNELS, SAMPLE_RATE};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CodecError {
    #[error("output buffer too small")]
    BufferTooSmall,
    #[error("invalid PCM frame byte length: {0}")]
    InvalidPcmLength(usize),
    #[error("opus codec error: {0}")]
    Opus(String),
    #[error("unsupported codec for encoding/decoding: {0:?}")]
    UnsupportedCodec(CodecId),
}

/// Configuration for creating an encoder.
#[derive(Debug, Clone, Copy)]
pub struct EncoderConfig {
    pub codec: CodecId,
    pub sample_rate: u32,
    pub channels: u16,
    pub opus_bitrate_bps: i32,
    pub opus_complexity: i32,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            codec: CodecId::Opus,
            sample_rate: SAMPLE_RATE,
            channels: CHANNELS,
            opus_bitrate_bps: 128_000,
            opus_complexity: 5,
        }
    }
}

/// Unified audio encoder (zero per-frame heap allocations after initialization).
pub enum AudioEncoder {
    Pcm16,
    Opus(Box<opus::OpusStreamEncoder>),
}

impl AudioEncoder {
    pub fn new(cfg: EncoderConfig) -> Result<Self, CodecError> {
        match cfg.codec {
            CodecId::Pcm16 => Ok(Self::Pcm16),
            CodecId::Opus => Ok(Self::Opus(Box::new(opus::OpusStreamEncoder::new(
                cfg.sample_rate as i32,
                cfg.channels as usize,
                cfg.opus_bitrate_bps,
                cfg.opus_complexity,
            )?))),
            other => Err(CodecError::UnsupportedCodec(other)),
        }
    }

    pub fn codec_id(&self) -> CodecId {
        match self {
            Self::Pcm16 => CodecId::Pcm16,
            Self::Opus(_) => CodecId::Opus,
        }
    }

    /// Encode interleaved stereo `f32` samples (`frame_samples * 2` floats) into `out`.
    pub fn encode(
        &mut self,
        pcm_f32: &[f32],
        frame_samples: usize,
        out: &mut [u8],
    ) -> Result<usize, CodecError> {
        match self {
            Self::Pcm16 => pcm::encode_pcm16(pcm_f32, out),
            Self::Opus(enc) => enc.encode(pcm_f32, frame_samples, out),
        }
    }
}

/// Unified audio decoder supporting both PCM16 and Opus + Packet Loss Concealment (PLC).
pub struct AudioDecoder {
    opus: opus::OpusStreamDecoder,
}

impl AudioDecoder {
    pub fn new(sample_rate: u32, channels: u16) -> Result<Self, CodecError> {
        Ok(Self {
            opus: opus::OpusStreamDecoder::new(sample_rate as i32, channels as usize)?,
        })
    }

    /// Decode an incoming packet of any supported `CodecId` into interleaved stereo `f32` samples.
    /// Returns the number of `f32` samples written (`frame_samples * channels`).
    pub fn decode(
        &mut self,
        codec: CodecId,
        payload: &[u8],
        frame_samples: usize,
        out_f32: &mut [f32],
    ) -> Result<usize, CodecError> {
        let needed = frame_samples * (CHANNELS as usize);
        if out_f32.len() < needed {
            return Err(CodecError::BufferTooSmall);
        }
        match codec {
            CodecId::Pcm16 => pcm::decode_pcm16(payload, out_f32),
            CodecId::Opus => self.opus.decode(payload, frame_samples, out_f32),
            CodecId::Silence => {
                out_f32[..needed].fill(0.0);
                Ok(needed)
            }
        }
    }

    /// Conceal a lost packet smoothly (Opus native PLC for Opus mode, soft decay for PCM).
    pub fn decode_plc(
        &mut self,
        active_codec: CodecId,
        frame_samples: usize,
        out_f32: &mut [f32],
    ) -> Result<usize, CodecError> {
        let needed = frame_samples * (CHANNELS as usize);
        if out_f32.len() < needed {
            return Err(CodecError::BufferTooSmall);
        }
        match active_codec {
            CodecId::Opus => self.opus.decode_plc(frame_samples, out_f32),
            _ => {
                out_f32[..needed].fill(0.0);
                Ok(needed)
            }
        }
    }
}
