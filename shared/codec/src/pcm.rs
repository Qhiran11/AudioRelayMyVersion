//! Zero-latency 16-bit Little-Endian PCM encoder/decoder for USB RNDIS mode.

use crate::CodecError;

/// Encode normalized `f32` samples `[-1.0, 1.0]` into little-endian `i16` bytes.
#[inline]
pub fn encode_pcm16(input_f32: &[f32], out_bytes: &mut [u8]) -> Result<usize, CodecError> {
    let needed = input_f32.len() * 2;
    if out_bytes.len() < needed {
        return Err(CodecError::BufferTooSmall);
    }
    for (i, &sample) in input_f32.iter().enumerate() {
        let clamped = sample.clamp(-1.0, 1.0);
        let q = (clamped * 32767.0).round() as i16;
        let bytes = q.to_le_bytes();
        out_bytes[i * 2] = bytes[0];
        out_bytes[i * 2 + 1] = bytes[1];
    }
    Ok(needed)
}

/// Decode little-endian `i16` bytes back into normalized `f32` samples `[-1.0, 1.0]`.
#[inline]
pub fn decode_pcm16(input_bytes: &[u8], out_f32: &mut [f32]) -> Result<usize, CodecError> {
    if input_bytes.len() % 2 != 0 {
        return Err(CodecError::InvalidPcmLength(input_bytes.len()));
    }
    let samples = input_bytes.len() / 2;
    if out_f32.len() < samples {
        return Err(CodecError::BufferTooSmall);
    }
    const INV_SCALE: f32 = 1.0 / 32768.0;
    for (i, chunk) in input_bytes.chunks_exact(2).enumerate() {
        let q = i16::from_le_bytes([chunk[0], chunk[1]]);
        out_f32[i] = (q as f32) * INV_SCALE;
    }
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm16_roundtrip_accuracy() {
        let src = [0.0f32, 0.5, -0.5, 1.0, -1.0, 0.1234];
        let mut bytes = [0u8; 12];
        let n = encode_pcm16(&src, &mut bytes).unwrap();
        assert_eq!(n, 12);

        let mut dst = [0.0f32; 6];
        let s = decode_pcm16(&bytes, &mut dst).unwrap();
        assert_eq!(s, 6);
        for (a, b) in src.iter().zip(dst.iter()) {
            assert!((a - b).abs() < 0.0005, "mismatch: {a} vs {b}");
        }
    }
}
