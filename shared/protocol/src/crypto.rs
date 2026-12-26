//! Cryptographic primitives for SoundBridge TOFU authentication and audio stream encryption.
//!
//! - Device identity: **Ed25519** (32-byte keypair, deterministic 16-byte Device ID = SHA256(pk)[0..16])
//! - Per-session forward secrecy: **X25519 (ECDH)** + **HKDF-SHA256**
//! - Audio frame AEAD encryption: **ChaCha20-Poly1305** (hardware-independent speed on Snapdragon 665)

use chacha20poly1305::{
    aead::{AeadInPlace, KeyInit},
    ChaCha20Poly1305, Key, Nonce, Tag,
};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519Secret};

use crate::packet::{AudioHeader, ProtocolError, AEAD_TAG_SIZE, AUDIO_HEADER_SIZE};

/// Persistent Ed25519 device identity (generated once and stored securely on disk / Keystore).
#[derive(Clone)]
pub struct DeviceIdentity {
    signing_key: SigningKey,
    device_id: [u8; 16],
}

impl DeviceIdentity {
    /// Generate a brand new cryptographically secure identity.
    pub fn generate() -> Self {
        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        Self::from_seed(seed)
    }

    /// Reconstruct identity from a persisted 32-byte seed.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let signing_key = SigningKey::from_bytes(&seed);
        let pub_bytes = signing_key.verifying_key().to_bytes();
        let device_id = derive_device_id(&pub_bytes);
        Self {
            signing_key,
            device_id,
        }
    }

    /// Export 32-byte secret seed for local secure persistence.
    pub fn seed_bytes(&self) -> [u8; 32] {
        self.signing_key.to_bytes()
    }

    /// 32-byte Ed25519 public key.
    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    /// 16-byte stable device identifier (`SHA256(public_key)[..16]`).
    pub fn device_id(&self) -> [u8; 16] {
        self.device_id
    }

    /// Hex-encoded device identifier for UI display.
    pub fn device_id_hex(&self) -> String {
        hex::encode(self.device_id)
    }

    /// Sign arbitrary handshake bytes with Ed25519.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing_key.sign(message).to_bytes()
    }

    /// Verify a peer's Ed25519 signature.
    pub fn verify(
        peer_public_key: &[u8; 32],
        message: &[u8],
        signature: &[u8; 64],
    ) -> Result<(), ProtocolError> {
        let vk = VerifyingKey::from_bytes(peer_public_key)
            .map_err(|_| ProtocolError::InvalidSignature)?;
        let sig = Signature::from_bytes(signature);
        vk.verify(message, &sig)
            .map_err(|_| ProtocolError::InvalidSignature)
    }
}

/// Deterministic 16-byte Device ID from a 32-byte Ed25519 public key.
pub fn derive_device_id(ed25519_pk: &[u8; 32]) -> [u8; 16] {
    let digest = Sha256::digest(ed25519_pk);
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest[..16]);
    id
}

/// Compute non-plaintext PIN proof so the 6-digit pairing PIN never travels raw over Wi-Fi.
pub fn compute_pin_proof(pin: &str, client_pk: &[u8; 32], server_pk: &[u8; 32]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"soundbridge-pin-v1:");
    hasher.update(pin.trim().as_bytes());
    hasher.update(client_pk);
    hasher.update(server_pk);
    let out = hasher.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// Generate a random 16-byte handshake nonce.
pub fn random_nonce_16() -> [u8; 16] {
    let mut n = [0u8; 16];
    OsRng.fill_bytes(&mut n);
    n
}

/// Generate a random 6-digit pairing PIN (000000..999999).
pub fn random_pairing_pin() -> String {
    let val = OsRng.next_u32() % 1_000_000;
    format!("{val:06}")
}

/// Per-session ephemeral X25519 key pair for Forward Secrecy.
pub struct EphemeralKeyPair {
    secret: X25519Secret,
    public: [u8; 32],
}

impl EphemeralKeyPair {
    pub fn generate() -> Self {
        let secret = X25519Secret::random_from_rng(OsRng);
        let public = X25519PublicKey::from(&secret).to_bytes();
        Self { secret, public }
    }

    pub fn public_bytes(&self) -> [u8; 32] {
        self.public
    }

    /// Complete Diffie-Hellman and derive the ChaCha20-Poly1305 session cipher via HKDF-SHA256.
    pub fn derive_cipher(
        &self,
        peer_x25519_pk: &[u8; 32],
        client_nonce: &[u8; 16],
        server_nonce: &[u8; 16],
    ) -> SessionCipher {
        let peer_pub = X25519PublicKey::from(*peer_x25519_pk);
        let shared = self.secret.diffie_hellman(&peer_pub);

        let mut salt = [0u8; 32];
        salt[..16].copy_from_slice(client_nonce);
        salt[16..].copy_from_slice(server_nonce);

        let hk = Hkdf::<Sha256>::new(Some(&salt), shared.as_bytes());
        let mut okm = [0u8; 32];
        hk.expand(b"soundbridge-v1-aead-key", &mut okm)
            .expect("32-byte HKDF output is always valid");

        SessionCipher::from_key_bytes(&okm)
    }
}

/// AEAD cipher for hot-path audio packets (zero heap allocation per packet).
#[derive(Clone)]
pub struct SessionCipher {
    cipher: ChaCha20Poly1305,
}

impl SessionCipher {
    pub fn from_key_bytes(key: &[u8; 32]) -> Self {
        let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
        Self { cipher }
    }

    /// Construct a unique 96-bit ChaCha20 nonce directly from `(session_id, seq)`.
    #[inline]
    fn build_nonce(session_id: u32, seq: u32) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[0..4].copy_from_slice(&session_id.to_le_bytes());
        n[4..8].copy_from_slice(&seq.to_le_bytes());
        // Bytes 8..12 reserved (0) — monotonic u32 seq supports >248 days continuous streaming at 5ms frames.
        n
    }

    /// Encrypt an audio payload into `out_packet` with zero heap allocations.
    ///
    /// Layout: `[16B AudioHeader (AAD)] [ciphertext (payload.len())] [16B Poly1305 tag]`.
    pub fn encrypt_audio(
        &self,
        header: &AudioHeader,
        plaintext_payload: &[u8],
        out_packet: &mut [u8],
    ) -> Result<usize, ProtocolError> {
        let total = AUDIO_HEADER_SIZE + plaintext_payload.len() + AEAD_TAG_SIZE;
        if out_packet.len() < total {
            return Err(ProtocolError::BufferTooSmall);
        }

        header.encode_into(&mut out_packet[..AUDIO_HEADER_SIZE])?;
        let payload_end = AUDIO_HEADER_SIZE + plaintext_payload.len();
        out_packet[AUDIO_HEADER_SIZE..payload_end].copy_from_slice(plaintext_payload);

        let (aad, rest) = out_packet.split_at_mut(AUDIO_HEADER_SIZE);
        let (cipher_slice, tag_slice) = rest.split_at_mut(plaintext_payload.len());

        let nonce_bytes = Self::build_nonce(header.session_id, header.seq);
        let tag = self
            .cipher
            .encrypt_in_place_detached(Nonce::from_slice(&nonce_bytes), aad, cipher_slice)
            .map_err(|_| ProtocolError::CryptoFailure)?;

        tag_slice[..AEAD_TAG_SIZE].copy_from_slice(tag.as_slice());
        Ok(total)
    }

    /// Authenticate and decrypt an incoming audio datagram into `out_plaintext` with zero allocations.
    pub fn decrypt_audio(
        &self,
        packet: &[u8],
        out_plaintext: &mut [u8],
    ) -> Result<(AudioHeader, usize), ProtocolError> {
        if packet.len() < AUDIO_HEADER_SIZE + AEAD_TAG_SIZE {
            return Err(ProtocolError::TooShort {
                expected: AUDIO_HEADER_SIZE + AEAD_TAG_SIZE,
                actual: packet.len(),
            });
        }

        let header = AudioHeader::decode(packet)?;
        let aad = &packet[..AUDIO_HEADER_SIZE];
        let payload_len = packet.len() - AUDIO_HEADER_SIZE - AEAD_TAG_SIZE;
        if out_plaintext.len() < payload_len {
            return Err(ProtocolError::BufferTooSmall);
        }

        let ciphertext = &packet[AUDIO_HEADER_SIZE..AUDIO_HEADER_SIZE + payload_len];
        let tag_bytes = &packet[AUDIO_HEADER_SIZE + payload_len..];
        let dst = &mut out_plaintext[..payload_len];
        dst.copy_from_slice(ciphertext);

        let nonce_bytes = Self::build_nonce(header.session_id, header.seq);
        self.cipher
            .decrypt_in_place_detached(
                Nonce::from_slice(&nonce_bytes),
                aad,
                dst,
                Tag::from_slice(tag_bytes),
            )
            .map_err(|_| ProtocolError::CryptoFailure)?;

        Ok((header, payload_len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::{audio_flags, CodecId, MAX_UDP_PACKET_SIZE};

    #[test]
    fn roundtrip_handshake_and_audio_aead() {
        let server_id = DeviceIdentity::generate();
        let client_id = DeviceIdentity::generate();

        let server_eph = EphemeralKeyPair::generate();
        let client_eph = EphemeralKeyPair::generate();
        let c_nonce = random_nonce_16();
        let s_nonce = random_nonce_16();

        let sig = client_id.sign(&c_nonce);
        DeviceIdentity::verify(&client_id.public_key_bytes(), &c_nonce, &sig).unwrap();

        let server_cipher = server_eph.derive_cipher(&client_eph.public_bytes(), &c_nonce, &s_nonce);
        let client_cipher = client_eph.derive_cipher(&server_eph.public_bytes(), &c_nonce, &s_nonce);

        let header = AudioHeader {
            session_id: 0xDEAD_BEEF,
            seq: 42,
            codec: CodecId::Opus,
            flags: audio_flags::INBAND_FEC,
            frame_samples: 480,
        };
        let payload = b"encoded-opus-frame-bytes";
        let mut wire = [0u8; MAX_UDP_PACKET_SIZE];
        let n = server_cipher
            .encrypt_audio(&header, payload, &mut wire)
            .unwrap();

        let mut plain = [0u8; MAX_UDP_PACKET_SIZE];
        let (dec_hdr, dec_len) = client_cipher.decrypt_audio(&wire[..n], &mut plain).unwrap();
        assert_eq!(dec_hdr, header);
        assert_eq!(&plain[..dec_len], payload);

        // Tampering with header (AAD) must fail authentication
        wire[12] ^= 0x01;
        assert!(client_cipher.decrypt_audio(&wire[..n], &mut plain).is_err());

        // Pin proof consistency
        let p1 = compute_pin_proof("123456", &client_id.public_key_bytes(), &server_id.public_key_bytes());
        let p2 = compute_pin_proof("123456", &client_id.public_key_bytes(), &server_id.public_key_bytes());
        let p3 = compute_pin_proof("654321", &client_id.public_key_bytes(), &server_id.public_key_bytes());
        assert_eq!(p1, p2);
        assert_ne!(p1, p3);
    }
}
