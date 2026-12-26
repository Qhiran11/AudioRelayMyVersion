//! Binary wire framing for SoundBridge v1.
//!
//! Designed for zero-allocation hot-path audio delivery and minimal UDP overhead.
//! All multi-byte integers are encoded in little-endian byte order.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Two-byte protocol magic header (`"SB"`).
pub const MAGIC: [u8; 2] = *b"SB";

/// Wire protocol version.
pub const PROTOCOL_VERSION: u8 = 1;

/// Default UDP port for control + audio traffic.
pub const DEFAULT_UDP_PORT: u16 = 45880;

/// Default localhost-only port for the desktop on-demand Web UI.
pub const DEFAULT_WEBUI_PORT: u16 = 45881;

/// DNS-SD / mDNS service type advertised passively by the Windows daemon.
pub const MDNS_SERVICE_TYPE: &str = "_soundbridge._udp.local.";

/// Canonical internal sample rate (48 kHz — native for Opus and modern Windows/Android mixers).
pub const SAMPLE_RATE: u32 = 48_000;

/// Canonical channel count (Stereo).
pub const CHANNELS: u16 = 2;

/// Frame size for USB RNDIS Raw PCM16 mode: 5 ms @ 48 kHz = 240 samples/channel.
/// Payload = 240 * 2 ch * 2 bytes = 960 bytes -> total UDP packet 992 bytes (< 1472 MTU, zero fragmentation!).
pub const USB_PCM_FRAME_SAMPLES: u16 = 240;

/// Frame size for Wi-Fi LAN Opus mode: 10 ms @ 48 kHz = 480 samples/channel.
/// Payload ~120-160 bytes -> ultra-compact for congested 2.4 GHz Wi-Fi.
pub const WIFI_OPUS_FRAME_SAMPLES: u16 = 480;

/// Fixed plaintext header length for `AudioFrame` packets (also authenticated as AEAD AAD).
pub const AUDIO_HEADER_SIZE: usize = 16;

/// Poly1305 AEAD tag size in bytes.
pub const AEAD_TAG_SIZE: usize = 16;

/// Maximum unencrypted audio payload per UDP packet (fits comfortably under 1500-byte Ethernet/RNDIS MTU).
pub const MAX_AUDIO_PAYLOAD: usize = 1280;

/// Maximum total UDP datagram buffer size.
pub const MAX_UDP_PACKET_SIZE: usize = 1450;

/// Header flags bitmask for `AudioHeader::flags`.
pub mod audio_flags {
    /// Stream is travelling over USB RNDIS transport.
    pub const USB_TRANSPORT: u8 = 0b0000_0001;
    /// Opus in-band FEC information is present.
    pub const INBAND_FEC: u8 = 0b0000_0010;
    /// Stream discontinuity / reset marker (e.g., after wake or audio device switch).
    pub const DISCONTINUITY: u8 = 0b0000_0100;
}

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("packet too short: expected at least {expected} bytes, got {actual}")]
    TooShort { expected: usize, actual: usize },
    #[error("invalid protocol magic bytes")]
    InvalidMagic,
    #[error("unsupported protocol version: {0}")]
    UnsupportedVersion(u8),
    #[error("unknown packet type: 0x{0:02x}")]
    UnknownPacketType(u8),
    #[error("unknown codec id: {0}")]
    UnknownCodec(u8),
    #[error("buffer too small for serialization")]
    BufferTooSmall,
    #[error("invalid UTF-8 string in packet")]
    InvalidUtf8,
    #[error("cryptographic authentication or decryption failed")]
    CryptoFailure,
    #[error("invalid signature")]
    InvalidSignature,
    #[error("pairing rejected (status {0})")]
    PairingRejected(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum PacketType {
    PairRequest = 0x01,
    PairResponse = 0x02,
    Hello = 0x03,
    HelloAck = 0x04,
    AudioFrame = 0x10,
    Keepalive = 0x11,
    Disconnect = 0x12,
    Probe = 0x13,
    ProbeAck = 0x14,
}

impl TryFrom<u8> for PacketType {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0x01 => Ok(Self::PairRequest),
            0x02 => Ok(Self::PairResponse),
            0x03 => Ok(Self::Hello),
            0x04 => Ok(Self::HelloAck),
            0x10 => Ok(Self::AudioFrame),
            0x11 => Ok(Self::Keepalive),
            0x12 => Ok(Self::Disconnect),
            0x13 => Ok(Self::Probe),
            0x14 => Ok(Self::ProbeAck),
            other => Err(ProtocolError::UnknownPacketType(other)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum CodecId {
    /// Raw 16-bit signed little-endian stereo PCM (0 ms codec latency, ideal for USB RNDIS).
    Pcm16 = 0,
    /// Opus stereo (low-latency compressed, ideal for 2.4 GHz / 5 GHz Wi-Fi LAN).
    Opus = 1,
    /// DTX silence marker (carries 0 audio bytes; keeps receiver synchronized while saving battery).
    Silence = 2,
}

impl TryFrom<u8> for CodecId {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Pcm16),
            1 => Ok(Self::Opus),
            2 => Ok(Self::Silence),
            other => Err(ProtocolError::UnknownCodec(other)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum TransportKind {
    WifiLan = 0,
    UsbRndis = 1,
}

impl From<u8> for TransportKind {
    fn from(value: u8) -> Self {
        match value {
            1 => Self::UsbRndis,
            _ => Self::WifiLan,
        }
    }
}

/// Inspect the packet type of a raw UDP datagram without full deserialization.
pub fn peek_packet_type(buf: &[u8]) -> Result<PacketType, ProtocolError> {
    if buf.len() < 4 {
        return Err(ProtocolError::TooShort {
            expected: 4,
            actual: buf.len(),
        });
    }
    if buf[0..2] != MAGIC {
        return Err(ProtocolError::InvalidMagic);
    }
    if buf[2] != PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion(buf[2]));
    }
    PacketType::try_from(buf[3])
}

/// Compact 16-byte header for real-time audio packets (also authenticated as AEAD AAD).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioHeader {
    pub session_id: u32,
    pub seq: u32,
    pub codec: CodecId,
    pub flags: u8,
    pub frame_samples: u16,
}

impl AudioHeader {
    pub fn encode_into(&self, out: &mut [u8]) -> Result<(), ProtocolError> {
        if out.len() < AUDIO_HEADER_SIZE {
            return Err(ProtocolError::BufferTooSmall);
        }
        out[0..2].copy_from_slice(&MAGIC);
        out[2] = PROTOCOL_VERSION;
        out[3] = PacketType::AudioFrame as u8;
        out[4..8].copy_from_slice(&self.session_id.to_le_bytes());
        out[8..12].copy_from_slice(&self.seq.to_le_bytes());
        out[12] = self.codec as u8;
        out[13] = self.flags;
        out[14..16].copy_from_slice(&self.frame_samples.to_le_bytes());
        Ok(())
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtocolError> {
        if buf.len() < AUDIO_HEADER_SIZE {
            return Err(ProtocolError::TooShort {
                expected: AUDIO_HEADER_SIZE,
                actual: buf.len(),
            });
        }
        if peek_packet_type(buf)? != PacketType::AudioFrame {
            return Err(ProtocolError::UnknownPacketType(buf[3]));
        }
        let session_id = u32::from_le_bytes(buf[4..8].try_into().unwrap());
        let seq = u32::from_le_bytes(buf[8..12].try_into().unwrap());
        let codec = CodecId::try_from(buf[12])?;
        let flags = buf[13];
        let frame_samples = u16::from_le_bytes(buf[14..16].try_into().unwrap());
        Ok(Self {
            session_id,
            seq,
            codec,
            flags,
            frame_samples,
        })
    }

    pub fn is_usb(&self) -> bool {
        (self.flags & audio_flags::USB_TRANSPORT) != 0
    }
}

/// Fast zero-polling unicast discovery probe (`0x13`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbePacket {
    pub client_device_id: [u8; 16],
    pub nonce: u64,
}

impl ProbePacket {
    pub const SIZE: usize = 4 + 16 + 8;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..2].copy_from_slice(&MAGIC);
        out[2] = PROTOCOL_VERSION;
        out[3] = PacketType::Probe as u8;
        out[4..20].copy_from_slice(&self.client_device_id);
        out[20..28].copy_from_slice(&self.nonce.to_le_bytes());
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtocolError> {
        if buf.len() < Self::SIZE {
            return Err(ProtocolError::TooShort {
                expected: Self::SIZE,
                actual: buf.len(),
            });
        }
        let mut client_device_id = [0u8; 16];
        client_device_id.copy_from_slice(&buf[4..20]);
        let nonce = u64::from_le_bytes(buf[20..28].try_into().unwrap());
        Ok(Self {
            client_device_id,
            nonce,
        })
    }
}

/// Response to `Probe` (`0x14`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeAckPacket {
    pub server_device_id: [u8; 16],
    pub server_public_key: [u8; 32],
    pub nonce: u64,
    pub udp_port: u16,
    pub is_usb: bool,
    pub is_paired: bool,
    pub server_name: String,
}

impl ProbeAckPacket {
    pub fn encode(&self) -> Vec<u8> {
        let name_bytes = self.server_name.as_bytes();
        let name_len = name_bytes.len().min(64) as u8;
        let mut out = Vec::with_capacity(65 + name_len as usize);
        out.extend_from_slice(&MAGIC);
        out.push(PROTOCOL_VERSION);
        out.push(PacketType::ProbeAck as u8);
        out.extend_from_slice(&self.server_device_id);
        out.extend_from_slice(&self.server_public_key);
        out.extend_from_slice(&self.nonce.to_le_bytes());
        out.extend_from_slice(&self.udp_port.to_le_bytes());
        out.push(u8::from(self.is_usb));
        out.push(u8::from(self.is_paired));
        out.push(name_len);
        out.extend_from_slice(&name_bytes[..name_len as usize]);
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtocolError> {
        const FIXED: usize = 4 + 16 + 32 + 8 + 2 + 1 + 1 + 1;
        if buf.len() < FIXED {
            return Err(ProtocolError::TooShort {
                expected: FIXED,
                actual: buf.len(),
            });
        }
        let mut server_device_id = [0u8; 16];
        server_device_id.copy_from_slice(&buf[4..20]);
        let mut server_public_key = [0u8; 32];
        server_public_key.copy_from_slice(&buf[20..52]);
        let nonce = u64::from_le_bytes(buf[52..60].try_into().unwrap());
        let udp_port = u16::from_le_bytes(buf[60..62].try_into().unwrap());
        let is_usb = buf[62] != 0;
        let is_paired = buf[63] != 0;
        let name_len = buf[64] as usize;
        if buf.len() < FIXED + name_len {
            return Err(ProtocolError::TooShort {
                expected: FIXED + name_len,
                actual: buf.len(),
            });
        }
        let server_name = String::from_utf8(buf[FIXED..FIXED + name_len].to_vec())
            .map_err(|_| ProtocolError::InvalidUtf8)?;
        Ok(Self {
            server_device_id,
            server_public_key,
            nonce,
            udp_port,
            is_usb,
            is_paired,
            server_name,
        })
    }
}

/// One-time TOFU pairing request (`0x01`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairRequestPacket {
    pub client_device_id: [u8; 16],
    pub client_ed25519_pk: [u8; 32],
    pub pin_proof: [u8; 32],
    pub client_name: String,
}

impl PairRequestPacket {
    pub fn encode(&self) -> Vec<u8> {
        let name = self.client_name.as_bytes();
        let name_len = name.len().min(64) as u8;
        let mut out = Vec::with_capacity(85 + name_len as usize);
        out.extend_from_slice(&MAGIC);
        out.push(PROTOCOL_VERSION);
        out.push(PacketType::PairRequest as u8);
        out.extend_from_slice(&self.client_device_id);
        out.extend_from_slice(&self.client_ed25519_pk);
        out.extend_from_slice(&self.pin_proof);
        out.push(name_len);
        out.extend_from_slice(&name[..name_len as usize]);
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtocolError> {
        const FIXED: usize = 4 + 16 + 32 + 32 + 1;
        if buf.len() < FIXED {
            return Err(ProtocolError::TooShort {
                expected: FIXED,
                actual: buf.len(),
            });
        }
        let mut client_device_id = [0u8; 16];
        client_device_id.copy_from_slice(&buf[4..20]);
        let mut client_ed25519_pk = [0u8; 32];
        client_ed25519_pk.copy_from_slice(&buf[20..52]);
        let mut pin_proof = [0u8; 32];
        pin_proof.copy_from_slice(&buf[52..84]);
        let name_len = buf[84] as usize;
        if buf.len() < FIXED + name_len {
            return Err(ProtocolError::TooShort {
                expected: FIXED + name_len,
                actual: buf.len(),
            });
        }
        let client_name = String::from_utf8(buf[FIXED..FIXED + name_len].to_vec())
            .map_err(|_| ProtocolError::InvalidUtf8)?;
        Ok(Self {
            client_device_id,
            client_ed25519_pk,
            pin_proof,
            client_name,
        })
    }
}

/// One-time TOFU pairing response (`0x02`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairResponsePacket {
    pub status: u8, // 0 = OK, 1 = Invalid PIN, 2 = Pairing disabled
    pub server_device_id: [u8; 16],
    pub server_ed25519_pk: [u8; 32],
    pub signature: [u8; 64],
    pub server_name: String,
}

impl PairResponsePacket {
    pub const STATUS_OK: u8 = 0;
    pub const STATUS_BAD_PIN: u8 = 1;
    pub const STATUS_PAIRING_CLOSED: u8 = 2;

    pub fn encode(&self) -> Vec<u8> {
        let name = self.server_name.as_bytes();
        let name_len = name.len().min(64) as u8;
        let mut out = Vec::with_capacity(118 + name_len as usize);
        out.extend_from_slice(&MAGIC);
        out.push(PROTOCOL_VERSION);
        out.push(PacketType::PairResponse as u8);
        out.push(self.status);
        out.extend_from_slice(&self.server_device_id);
        out.extend_from_slice(&self.server_ed25519_pk);
        out.extend_from_slice(&self.signature);
        out.push(name_len);
        out.extend_from_slice(&name[..name_len as usize]);
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtocolError> {
        const FIXED: usize = 4 + 1 + 16 + 32 + 64 + 1;
        if buf.len() < FIXED {
            return Err(ProtocolError::TooShort {
                expected: FIXED,
                actual: buf.len(),
            });
        }
        let status = buf[4];
        let mut server_device_id = [0u8; 16];
        server_device_id.copy_from_slice(&buf[5..21]);
        let mut server_ed25519_pk = [0u8; 32];
        server_ed25519_pk.copy_from_slice(&buf[21..53]);
        let mut signature = [0u8; 64];
        signature.copy_from_slice(&buf[53..117]);
        let name_len = buf[117] as usize;
        if buf.len() < FIXED + name_len {
            return Err(ProtocolError::TooShort {
                expected: FIXED + name_len,
                actual: buf.len(),
            });
        }
        let server_name = String::from_utf8(buf[FIXED..FIXED + name_len].to_vec())
            .map_err(|_| ProtocolError::InvalidUtf8)?;
        Ok(Self {
            status,
            server_device_id,
            server_ed25519_pk,
            signature,
            server_name,
        })
    }
}

/// 1-RTT Silent Auth handshake initiated by a trusted client (`0x03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloPacket {
    pub client_device_id: [u8; 16],
    pub client_x25519_pk: [u8; 32],
    pub client_nonce: [u8; 16],
    pub preferred_codec: CodecId,
    pub transport_hint: TransportKind,
    pub signature: [u8; 64],
}

impl HelloPacket {
    pub const SIZE: usize = 4 + 16 + 32 + 16 + 1 + 1 + 64;

    pub fn signing_payload(&self) -> [u8; 16 + 32 + 16 + 2] {
        let mut m = [0u8; 66];
        m[0..16].copy_from_slice(&self.client_device_id);
        m[16..48].copy_from_slice(&self.client_x25519_pk);
        m[48..64].copy_from_slice(&self.client_nonce);
        m[64] = self.preferred_codec as u8;
        m[65] = self.transport_hint as u8;
        m
    }

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..2].copy_from_slice(&MAGIC);
        out[2] = PROTOCOL_VERSION;
        out[3] = PacketType::Hello as u8;
        out[4..20].copy_from_slice(&self.client_device_id);
        out[20..52].copy_from_slice(&self.client_x25519_pk);
        out[52..68].copy_from_slice(&self.client_nonce);
        out[68] = self.preferred_codec as u8;
        out[69] = self.transport_hint as u8;
        out[70..134].copy_from_slice(&self.signature);
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtocolError> {
        if buf.len() < Self::SIZE {
            return Err(ProtocolError::TooShort {
                expected: Self::SIZE,
                actual: buf.len(),
            });
        }
        let mut client_device_id = [0u8; 16];
        client_device_id.copy_from_slice(&buf[4..20]);
        let mut client_x25519_pk = [0u8; 32];
        client_x25519_pk.copy_from_slice(&buf[20..52]);
        let mut client_nonce = [0u8; 16];
        client_nonce.copy_from_slice(&buf[52..68]);
        let preferred_codec = CodecId::try_from(buf[68])?;
        let transport_hint = TransportKind::from(buf[69]);
        let mut signature = [0u8; 64];
        signature.copy_from_slice(&buf[70..134]);
        Ok(Self {
            client_device_id,
            client_x25519_pk,
            client_nonce,
            preferred_codec,
            transport_hint,
            signature,
        })
    }
}

/// 1-RTT Silent Auth response from the desktop server (`0x04`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloAckPacket {
    pub status: u8, // 0 = OK, 1 = Untrusted client, 2 = Bad signature
    pub server_device_id: [u8; 16],
    pub server_x25519_pk: [u8; 32],
    pub server_nonce: [u8; 16],
    pub session_id: u32,
    pub active_codec: CodecId,
    pub transport_kind: TransportKind,
    pub sample_rate: u32,
    pub frame_samples: u16,
    pub signature: [u8; 64],
}

impl HelloAckPacket {
    pub const STATUS_OK: u8 = 0;
    pub const STATUS_UNTRUSTED: u8 = 1;
    pub const STATUS_BAD_SIG: u8 = 2;
    pub const SIZE: usize = 4 + 1 + 16 + 32 + 16 + 4 + 1 + 1 + 4 + 2 + 64;

    pub fn signing_payload(&self, client_nonce: &[u8; 16]) -> [u8; 93] {
        let mut m = [0u8; 93];
        m[0] = self.status;
        m[1..17].copy_from_slice(&self.server_device_id);
        m[17..49].copy_from_slice(&self.server_x25519_pk);
        m[49..65].copy_from_slice(&self.server_nonce);
        m[65..81].copy_from_slice(client_nonce);
        m[81..85].copy_from_slice(&self.session_id.to_le_bytes());
        m[85] = self.active_codec as u8;
        m[86] = self.transport_kind as u8;
        m[87..91].copy_from_slice(&self.sample_rate.to_le_bytes());
        m[91..93].copy_from_slice(&self.frame_samples.to_le_bytes());
        m
    }

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..2].copy_from_slice(&MAGIC);
        out[2] = PROTOCOL_VERSION;
        out[3] = PacketType::HelloAck as u8;
        out[4] = self.status;
        out[5..21].copy_from_slice(&self.server_device_id);
        out[21..53].copy_from_slice(&self.server_x25519_pk);
        out[53..69].copy_from_slice(&self.server_nonce);
        out[69..73].copy_from_slice(&self.session_id.to_le_bytes());
        out[73] = self.active_codec as u8;
        out[74] = self.transport_kind as u8;
        out[75..79].copy_from_slice(&self.sample_rate.to_le_bytes());
        out[79..81].copy_from_slice(&self.frame_samples.to_le_bytes());
        out[81..145].copy_from_slice(&self.signature);
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtocolError> {
        if buf.len() < Self::SIZE {
            return Err(ProtocolError::TooShort {
                expected: Self::SIZE,
                actual: buf.len(),
            });
        }
        let status = buf[4];
        let mut server_device_id = [0u8; 16];
        server_device_id.copy_from_slice(&buf[5..21]);
        let mut server_x25519_pk = [0u8; 32];
        server_x25519_pk.copy_from_slice(&buf[21..53]);
        let mut server_nonce = [0u8; 16];
        server_nonce.copy_from_slice(&buf[53..69]);
        let session_id = u32::from_le_bytes(buf[69..73].try_into().unwrap());
        let active_codec = CodecId::try_from(buf[73])?;
        let transport_kind = TransportKind::from(buf[74]);
        let sample_rate = u32::from_le_bytes(buf[75..79].try_into().unwrap());
        let frame_samples = u16::from_le_bytes(buf[79..81].try_into().unwrap());
        let mut signature = [0u8; 64];
        signature.copy_from_slice(&buf[81..145]);
        Ok(Self {
            status,
            server_device_id,
            server_x25519_pk,
            server_nonce,
            session_id,
            active_codec,
            transport_kind,
            sample_rate,
            frame_samples,
            signature,
        })
    }
}

/// Bidirectional keepalive, RTT measurement, and telemetry packet (`0x11`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeepalivePacket {
    pub session_id: u32,
    pub is_pong: bool,
    pub transport_kind: TransportKind,
    pub timestamp_us: u64,
    pub buffer_ms: u16,
    pub lost_packets: u32,
}

impl KeepalivePacket {
    pub const SIZE: usize = 4 + 4 + 1 + 1 + 8 + 2 + 4;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..2].copy_from_slice(&MAGIC);
        out[2] = PROTOCOL_VERSION;
        out[3] = PacketType::Keepalive as u8;
        out[4..8].copy_from_slice(&self.session_id.to_le_bytes());
        out[8] = u8::from(self.is_pong);
        out[9] = self.transport_kind as u8;
        out[10..18].copy_from_slice(&self.timestamp_us.to_le_bytes());
        out[18..20].copy_from_slice(&self.buffer_ms.to_le_bytes());
        out[20..24].copy_from_slice(&self.lost_packets.to_le_bytes());
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtocolError> {
        if buf.len() < Self::SIZE {
            return Err(ProtocolError::TooShort {
                expected: Self::SIZE,
                actual: buf.len(),
            });
        }
        Ok(Self {
            session_id: u32::from_le_bytes(buf[4..8].try_into().unwrap()),
            is_pong: buf[8] != 0,
            transport_kind: TransportKind::from(buf[9]),
            timestamp_us: u64::from_le_bytes(buf[10..18].try_into().unwrap()),
            buffer_ms: u16::from_le_bytes(buf[18..20].try_into().unwrap()),
            lost_packets: u32::from_le_bytes(buf[20..24].try_into().unwrap()),
        })
    }
}

/// Graceful disconnect packet (`0x12`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisconnectPacket {
    pub session_id: u32,
    pub reason: u8,
}

impl DisconnectPacket {
    pub const SIZE: usize = 4 + 4 + 1;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..2].copy_from_slice(&MAGIC);
        out[2] = PROTOCOL_VERSION;
        out[3] = PacketType::Disconnect as u8;
        out[4..8].copy_from_slice(&self.session_id.to_le_bytes());
        out[8] = self.reason;
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtocolError> {
        if buf.len() < Self::SIZE {
            return Err(ProtocolError::TooShort {
                expected: Self::SIZE,
                actual: buf.len(),
            });
        }
        Ok(Self {
            session_id: u32::from_le_bytes(buf[4..8].try_into().unwrap()),
            reason: buf[8],
        })
    }
}
