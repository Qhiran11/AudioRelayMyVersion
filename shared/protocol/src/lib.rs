//! SoundBridge Shared Protocol, Cryptography, Adaptive Jitter Buffer, and DSP Utilities.
//!
//! This crate is compiled identically into both the Windows desktop daemon (`desktop/`)
//! and the Android native library (`android/native-core/`) to guarantee zero wire-format
//! divergence across platforms.

pub mod crypto;
pub mod dsp;
pub mod jitter;
pub mod packet;

pub use crypto::{DeviceIdentity, EphemeralKeyPair, SessionCipher};
pub use dsp::{DriftResampler, SilenceDetector, SoftLimiter};
pub use jitter::{AdaptiveJitterBuffer, JitterSnapshot, PopOutcome};
pub use packet::{
    AudioHeader, CodecId, DisconnectPacket, HelloAckPacket, HelloPacket, KeepalivePacket,
    PacketType, PairRequestPacket, PairResponsePacket, ProbeAckPacket, ProbePacket, ProtocolError,
    TransportKind, AUDIO_HEADER_SIZE, CHANNELS, DEFAULT_UDP_PORT, DEFAULT_WEBUI_PORT,
    MAX_AUDIO_PAYLOAD, MAX_UDP_PACKET_SIZE, MDNS_SERVICE_TYPE, PROTOCOL_VERSION, SAMPLE_RATE,
    USB_PCM_FRAME_SAMPLES, WIFI_OPUS_FRAME_SAMPLES,
};
