//! Unified UDP Transport & Hybrid Session Manager (USB RNDIS + Wi-Fi LAN).
//!
//! Responsibilities:
//! - Answers fast zero-polling `Probe` packets in < 1 ms
//! - Handles one-time TOFU `PairRequest` (PIN proof + Ed25519 signature)
//! - Handles 1-RTT Silent Auth `Hello` (Ed25519 verify + ephemeral X25519 ECDH -> ChaCha20-Poly1305)
//! - Automatically switches transport & codec seamlessly when USB RNDIS connects or disconnects
//! - Encodes 5 ms Raw PCM16 (USB) or 10 ms Pure-Rust Opus (Wi-Fi) with Soft Limiter & DTX Silence Sleep

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use log::{debug, info, warn};
use rand::RngCore;
use serde::Serialize;
use soundbridge_codec::{AudioEncoder, EncoderConfig};
use soundbridge_protocol::crypto::{compute_pin_proof, random_nonce_16, random_pairing_pin};
use soundbridge_protocol::packet::{audio_flags, peek_packet_type};
use soundbridge_protocol::{
    AudioHeader, CodecId, DeviceIdentity, DisconnectPacket, EphemeralKeyPair, HelloAckPacket,
    HelloPacket, KeepalivePacket, PacketType, PairRequestPacket, PairResponsePacket,
    ProbeAckPacket, ProbePacket, SessionCipher, SilenceDetector, SoftLimiter, TransportKind,
    CHANNELS, MAX_UDP_PACKET_SIZE, SAMPLE_RATE, USB_PCM_FRAME_SAMPLES, WIFI_OPUS_FRAME_SAMPLES,
};

use crate::audio::{AudioController, CAPTURE_CHUNK_SAMPLES};
use crate::config::DesktopConfig;
use crate::discovery::is_peer_on_usb_rndis;

/// Live telemetry exposed to System Tray & on-demand Web UI.
#[derive(Debug, Clone, Serialize)]
pub struct TelemetryState {
    pub connected: bool,
    pub client_name: String,
    pub client_addr: String,
    pub transport: String,
    pub codec: String,
    pub bitrate_kbps: u32,
    pub client_buffer_ms: u16,
    pub client_lost_packets: u32,
    pub packets_sent: u64,
    pub dtx_sleeping: bool,
    pub audio_paused: bool,
    pub pairing_pin: String,
    pub pairing_remaining_secs: u64,
}

impl Default for TelemetryState {
    fn default() -> Self {
        Self {
            connected: false,
            client_name: String::new(),
            client_addr: String::new(),
            transport: "Idle".to_string(),
            codec: "-".to_string(),
            bitrate_kbps: 0,
            client_buffer_ms: 0,
            client_lost_packets: 0,
            packets_sent: 0,
            dtx_sleeping: false,
            audio_paused: false,
            pairing_pin: String::new(),
            pairing_remaining_secs: 0,
        }
    }
}

pub struct PairingWindow {
    pub pin: String,
    pub expires_at: Instant,
}

impl PairingWindow {
    pub fn open(duration: Duration) -> Self {
        Self {
            pin: random_pairing_pin(),
            expires_at: Instant::now() + duration,
        }
    }

    pub fn remaining_secs(&self) -> u64 {
        self.expires_at
            .saturating_duration_since(Instant::now())
            .as_secs()
    }

    pub fn is_active(&self) -> bool {
        Instant::now() < self.expires_at
    }
}

pub struct SharedRuntime {
    pub config: Mutex<DesktopConfig>,
    pub identity: DeviceIdentity,
    pub telemetry: Mutex<TelemetryState>,
    pub pairing: Mutex<PairingWindow>,
    pub encoder_dirty: AtomicBool,
    pub disconnect_requested: AtomicBool,
    pub shutdown: AtomicBool,
}

impl SharedRuntime {
    pub fn new(config: DesktopConfig) -> Arc<Self> {
        let identity = config.identity();
        // Open an initial 10-minute pairing window on startup if no client is paired yet
        let initial_window = if config.trusted_clients.is_empty() {
            PairingWindow::open(Duration::from_secs(600))
        } else {
            PairingWindow {
                pin: random_pairing_pin(),
                expires_at: Instant::now(),
            }
        };
        Arc::new(Self {
            config: Mutex::new(config),
            identity,
            telemetry: Mutex::new(TelemetryState::default()),
            pairing: Mutex::new(initial_window),
            encoder_dirty: AtomicBool::new(false),
            disconnect_requested: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
        })
    }

    pub fn open_pairing_window(&self, secs: u64) -> String {
        let win = PairingWindow::open(Duration::from_secs(secs));
        let pin = win.pin.clone();
        if let Ok(mut g) = self.pairing.lock() {
            *g = win;
        }
        pin
    }
}

struct ActiveSession {
    session_id: u32,
    client_name: String,
    addr: SocketAddr,
    transport: TransportKind,
    codec: CodecId,
    frame_samples: u16,
    cipher: SessionCipher,
    seq: u32,
    last_rx: Instant,
    last_dtx_marker: Instant,
    packets_sent: u64,
    client_buffer_ms: u16,
    client_lost_packets: u32,
}

pub fn spawn_transport_thread(
    rt: Arc<SharedRuntime>,
    audio_rx: Receiver<Vec<f32>>,
    audio_ctrl: Arc<AudioController>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("soundbridge-udp-transport".to_string())
        .spawn(move || {
            let udp_port = rt
                .config
                .lock()
                .map(|c| c.udp_port)
                .unwrap_or(soundbridge_protocol::DEFAULT_UDP_PORT);

            let bind_addr = format!("0.0.0.0:{udp_port}");
            let socket = match UdpSocket::bind(&bind_addr) {
                Ok(s) => s,
                Err(e) => {
                    warn!("Failed to bind UDP {bind_addr}: {e}");
                    return;
                }
            };
            let _ = socket.set_nonblocking(true);
            info!("SoundBridge unified UDP transport listening on {bind_addr}");

            let mut session: Option<ActiveSession> = None;
            let mut encoder: Option<AudioEncoder> = None;
            let mut soft_limiter = SoftLimiter::new(SAMPLE_RATE);
            let mut silence_detector = SilenceDetector::new(400); // 400 * 5ms = 2.0s hold before DTX
            let mut opus_accum: Vec<f32> = Vec::with_capacity(WIFI_OPUS_FRAME_SAMPLES as usize * 2);

            let mut rx_buf = [0u8; MAX_UDP_PACKET_SIZE];
            let mut enc_buf = [0u8; MAX_UDP_PACKET_SIZE];
            let mut wire_buf = [0u8; MAX_UDP_PACKET_SIZE];

            let mut last_telemetry_sync = Instant::now();
            let mut dtx_sleeping = false;

            while !rt.shutdown.load(Ordering::Acquire) {
                // 1. Drain all incoming UDP control/keepalive packets (non-blocking)
                loop {
                    match socket.recv_from(&mut rx_buf) {
                        Ok((n, src)) => {
                            handle_incoming_packet(
                                &rt,
                                &socket,
                                &rx_buf[..n],
                                src,
                                &mut session,
                                &mut encoder,
                                &mut opus_accum,
                            );
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(e) => {
                            debug!("UDP recv_from error: {e}");
                            break;
                        }
                    }
                }

                // 2. Check manual disconnect or client timeout (12s without keepalive)
                if rt.disconnect_requested.swap(false, Ordering::AcqRel) {
                    if let Some(sess) = session.take() {
                        let disc = DisconnectPacket {
                            session_id: sess.session_id,
                            reason: 0,
                        };
                        let _ = socket.send_to(&disc.encode(), sess.addr);
                        info!("Disconnected client '{}' by user request", sess.client_name);
                    }
                }
                if let Some(ref sess) = session {
                    if sess.last_rx.elapsed() > Duration::from_secs(12) {
                        info!("Client '{}' timed out (no keepalive for 12s)", sess.client_name);
                        session = None;
                    }
                }

                // 3. Apply live settings changes (soft limiter, bitrate, codec preference)
                let (dtx_enabled, limiter_enabled, wifi_bitrate_bps) = rt
                    .config
                    .lock()
                    .map(|c| {
                        (
                            c.dtx_silence_enabled,
                            c.soft_limiter_enabled,
                            (c.wifi_bitrate_kbps as i32) * 1000,
                        )
                    })
                    .unwrap_or((true, true, 128_000));
                soft_limiter.set_enabled(limiter_enabled);

                if rt.encoder_dirty.swap(false, Ordering::AcqRel) {
                    if let Some(ref mut sess) = session {
                        let new_codec = if sess.transport == TransportKind::UsbRndis {
                            rt.config.lock().map(|c| c.usb_codec()).unwrap_or(CodecId::Pcm16)
                        } else {
                            CodecId::Opus
                        };
                        sess.codec = new_codec;
                        sess.frame_samples = if new_codec == CodecId::Pcm16 {
                            USB_PCM_FRAME_SAMPLES
                        } else {
                            WIFI_OPUS_FRAME_SAMPLES
                        };
                        encoder = build_encoder(new_codec, wifi_bitrate_bps);
                        opus_accum.clear();
                    }
                }

                // 4. Receive next 5 ms captured audio chunk (blocks up to 8 ms when idle -> ~0% CPU!)
                match audio_rx.recv_timeout(Duration::from_millis(8)) {
                    Ok(mut chunk) => {
                        if chunk.len() != CAPTURE_CHUNK_SAMPLES {
                            continue;
                        }
                        let Some(ref mut sess) = session else {
                            // Idle (no client connected): discard immediately, zero encoding cost!
                            continue;
                        };

                        soft_limiter.process_stereo_in_place(&mut chunk);

                        // DTX Silence Detection: stops sending audio frames after 2s of silence
                        let silent = dtx_enabled && silence_detector.is_silent_frame(&chunk);
                        dtx_sleeping = silent;
                        if silent {
                            opus_accum.clear();
                            if sess.last_dtx_marker.elapsed() >= Duration::from_secs(1) {
                                sess.last_dtx_marker = Instant::now();
                                let hdr = AudioHeader {
                                    session_id: sess.session_id,
                                    seq: sess.seq,
                                    codec: CodecId::Silence,
                                    flags: if sess.transport == TransportKind::UsbRndis {
                                        audio_flags::USB_TRANSPORT
                                    } else {
                                        0
                                    },
                                    frame_samples: sess.frame_samples,
                                };
                                if let Ok(wire_len) = sess.cipher.encrypt_audio(&hdr, &[], &mut wire_buf) {
                                    let _ = socket.send_to(&wire_buf[..wire_len], sess.addr);
                                    sess.seq = sess.seq.wrapping_add(1);
                                }
                            }
                            continue;
                        }

                        if encoder.is_none() {
                            encoder = build_encoder(sess.codec, wifi_bitrate_bps);
                        }

                        match sess.codec {
                            CodecId::Pcm16 => {
                                // Send immediately every 5 ms (240 frames -> 992 bytes encrypted UDP, 0 fragmentation!)
                                if let Some(ref mut enc) = encoder {
                                    if let Ok(enc_len) = enc.encode(&chunk, USB_PCM_FRAME_SAMPLES as usize, &mut enc_buf) {
                                        send_encrypted_frame(
                                            &socket,
                                            sess,
                                            &enc_buf[..enc_len],
                                            &mut wire_buf,
                                        );
                                    }
                                }
                            }
                            CodecId::Opus => {
                                // Accumulate two 5 ms chunks into one 10 ms Opus frame (480 samples/ch)
                                opus_accum.extend_from_slice(&chunk);
                                let needed = (WIFI_OPUS_FRAME_SAMPLES as usize) * (CHANNELS as usize);
                                if opus_accum.len() >= needed {
                                    if let Some(ref mut enc) = encoder {
                                        if let Ok(enc_len) = enc.encode(
                                            &opus_accum[..needed],
                                            WIFI_OPUS_FRAME_SAMPLES as usize,
                                            &mut enc_buf,
                                        ) {
                                            send_encrypted_frame(
                                                &socket,
                                                sess,
                                                &enc_buf[..enc_len],
                                                &mut wire_buf,
                                            );
                                        }
                                    }
                                    opus_accum.drain(..needed);
                                }
                            }
                            CodecId::Silence => {}
                        }
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                }

                // 5. Refresh shared telemetry snapshot every 250 ms
                if last_telemetry_sync.elapsed() >= Duration::from_millis(250) {
                    last_telemetry_sync = Instant::now();
                    let (pin, rem) = rt
                        .pairing
                        .lock()
                        .map(|p| {
                            if p.is_active() {
                                (p.pin.clone(), p.remaining_secs())
                            } else {
                                (String::new(), 0)
                            }
                        })
                        .unwrap_or_default();

                    if let Ok(mut t) = rt.telemetry.lock() {
                        t.audio_paused = audio_ctrl.paused.load(Ordering::Relaxed);
                        t.pairing_pin = pin;
                        t.pairing_remaining_secs = rem;
                        if let Some(ref sess) = session {
                            t.connected = true;
                            t.client_name = sess.client_name.clone();
                            t.client_addr = sess.addr.to_string();
                            t.transport = match sess.transport {
                                TransportKind::UsbRndis => "USB RNDIS".to_string(),
                                TransportKind::WifiLan => "Wi-Fi LAN".to_string(),
                            };
                            t.codec = match sess.codec {
                                CodecId::Pcm16 => "Raw PCM16 (5ms)".to_string(),
                                CodecId::Opus => "Opus (10ms)".to_string(),
                                CodecId::Silence => "DTX".to_string(),
                            };
                            t.bitrate_kbps = if sess.codec == CodecId::Pcm16 {
                                1536
                            } else {
                                (wifi_bitrate_bps / 1000) as u32
                            };
                            t.client_buffer_ms = sess.client_buffer_ms;
                            t.client_lost_packets = sess.client_lost_packets;
                            t.packets_sent = sess.packets_sent;
                            t.dtx_sleeping = dtx_sleeping;
                        } else {
                            t.connected = false;
                            t.client_name.clear();
                            t.client_addr.clear();
                            t.transport = "Standby".to_string();
                            t.codec = "-".to_string();
                            t.bitrate_kbps = 0;
                            t.client_buffer_ms = 0;
                            t.client_lost_packets = 0;
                            t.packets_sent = 0;
                            t.dtx_sleeping = false;
                        }
                    }
                }
            }
            info!("SoundBridge UDP transport thread exited cleanly");
        })
        .expect("failed to spawn UDP transport thread")
}

fn build_encoder(codec: CodecId, wifi_bitrate_bps: i32) -> Option<AudioEncoder> {
    let cfg = EncoderConfig {
        codec,
        sample_rate: SAMPLE_RATE,
        channels: CHANNELS,
        opus_bitrate_bps: wifi_bitrate_bps,
        opus_complexity: 5,
    };
    match AudioEncoder::new(cfg) {
        Ok(enc) => Some(enc),
        Err(e) => {
            warn!("Failed to initialize encoder {codec:?}: {e}");
            None
        }
    }
}

fn send_encrypted_frame(
    socket: &UdpSocket,
    sess: &mut ActiveSession,
    encoded: &[u8],
    wire_buf: &mut [u8],
) {
    let mut flags = 0u8;
    if sess.transport == TransportKind::UsbRndis {
        flags |= audio_flags::USB_TRANSPORT;
    } else if sess.codec == CodecId::Opus {
        flags |= audio_flags::INBAND_FEC;
    }

    let hdr = AudioHeader {
        session_id: sess.session_id,
        seq: sess.seq,
        codec: sess.codec,
        flags,
        frame_samples: sess.frame_samples,
    };
    if let Ok(n) = sess.cipher.encrypt_audio(&hdr, encoded, wire_buf) {
        let _ = socket.send_to(&wire_buf[..n], sess.addr);
        sess.seq = sess.seq.wrapping_add(1);
        sess.packets_sent += 1;
    }
}

fn handle_incoming_packet(
    rt: &Arc<SharedRuntime>,
    socket: &UdpSocket,
    data: &[u8],
    src: SocketAddr,
    session: &mut Option<ActiveSession>,
    encoder: &mut Option<AudioEncoder>,
    opus_accum: &mut Vec<f32>,
) {
    let Ok(pkt_type) = peek_packet_type(data) else {
        return;
    };

    match pkt_type {
        PacketType::Probe => {
            let Ok(probe) = ProbePacket::decode(data) else {
                return;
            };
            let (server_name, udp_port, is_paired) = rt
                .config
                .lock()
                .map(|c| {
                    (
                        c.server_name.clone(),
                        c.udp_port,
                        c.find_trusted_client(&probe.client_device_id).is_some(),
                    )
                })
                .unwrap_or_else(|_| ("SoundBridge".to_string(), 45880, false));
            let ack = ProbeAckPacket {
                server_device_id: rt.identity.device_id(),
                server_public_key: rt.identity.public_key_bytes(),
                nonce: probe.nonce,
                udp_port,
                is_usb: is_peer_on_usb_rndis(src.ip()),
                is_paired,
                server_name,
            };
            let _ = socket.send_to(&ack.encode(), src);
        }

        PacketType::PairRequest => {
            let Ok(req) = PairRequestPacket::decode(data) else {
                return;
            };
            let server_pk = rt.identity.public_key_bytes();
            let server_id = rt.identity.device_id();
            let server_name = rt
                .config
                .lock()
                .map(|c| c.server_name.clone())
                .unwrap_or_else(|_| "SoundBridge".to_string());

            let status = {
                let win = rt.pairing.lock().unwrap();
                if !win.is_active() {
                    PairResponsePacket::STATUS_PAIRING_CLOSED
                } else {
                    let expected = compute_pin_proof(&win.pin, &req.client_ed25519_pk, &server_pk);
                    if expected == req.pin_proof {
                        PairResponsePacket::STATUS_OK
                    } else {
                        PairResponsePacket::STATUS_BAD_PIN
                    }
                }
            };

            if status == PairResponsePacket::STATUS_OK {
                if let Ok(mut cfg) = rt.config.lock() {
                    cfg.upsert_trusted_client(
                        &req.client_device_id,
                        &req.client_ed25519_pk,
                        req.client_name.clone(),
                    );
                }
                info!("Paired new trusted device '{}' from {src}", req.client_name);
            } else {
                warn!("Rejected PairRequest from {src} (status={status})");
            }

            let mut sig_msg = Vec::with_capacity(49);
            sig_msg.push(status);
            sig_msg.extend_from_slice(&req.client_device_id);
            sig_msg.extend_from_slice(&server_pk);
            let signature = rt.identity.sign(&sig_msg);

            let resp = PairResponsePacket {
                status,
                server_device_id: server_id,
                server_ed25519_pk: server_pk,
                signature,
                server_name,
            };
            let _ = socket.send_to(&resp.encode(), src);
        }

        PacketType::Hello => {
            let Ok(hello) = HelloPacket::decode(data) else {
                return;
            };
            let (trusted, usb_codec, wifi_bitrate_bps) = rt
                .config
                .lock()
                .map(|c| {
                    (
                        c.find_trusted_client(&hello.client_device_id),
                        c.usb_codec(),
                        (c.wifi_bitrate_kbps as i32) * 1000,
                    )
                })
                .unwrap_or((None, CodecId::Pcm16, 128_000));

            let Some((client_pk, client_name)) = trusted else {
                warn!("Rejected Hello from untrusted device at {src}");
                let ack = make_reject_hello_ack(&rt.identity, HelloAckPacket::STATUS_UNTRUSTED, &hello.client_nonce);
                let _ = socket.send_to(&ack.encode(), src);
                return;
            };

            if DeviceIdentity::verify(&client_pk, &hello.signing_payload(), &hello.signature).is_err() {
                warn!("Rejected Hello with invalid signature from {src}");
                let ack = make_reject_hello_ack(&rt.identity, HelloAckPacket::STATUS_BAD_SIG, &hello.client_nonce);
                let _ = socket.send_to(&ack.encode(), src);
                return;
            }

            let detected_usb = is_peer_on_usb_rndis(src.ip())
                || hello.transport_hint == TransportKind::UsbRndis;
            let transport = if detected_usb {
                TransportKind::UsbRndis
            } else {
                TransportKind::WifiLan
            };

            let active_codec = match (transport, hello.preferred_codec) {
                (TransportKind::UsbRndis, CodecId::Pcm16) => usb_codec,
                (TransportKind::UsbRndis, CodecId::Opus) => CodecId::Opus,
                _ => CodecId::Opus,
            };
            let frame_samples = if active_codec == CodecId::Pcm16 {
                USB_PCM_FRAME_SAMPLES
            } else {
                WIFI_OPUS_FRAME_SAMPLES
            };

            let server_eph = EphemeralKeyPair::generate();
            let server_nonce = random_nonce_16();
            let session_id = rand::rngs::OsRng.next_u32().max(1);
            let cipher = server_eph.derive_cipher(
                &hello.client_x25519_pk,
                &hello.client_nonce,
                &server_nonce,
            );

            let mut ack = HelloAckPacket {
                status: HelloAckPacket::STATUS_OK,
                server_device_id: rt.identity.device_id(),
                server_x25519_pk: server_eph.public_bytes(),
                server_nonce,
                session_id,
                active_codec,
                transport_kind: transport,
                sample_rate: SAMPLE_RATE,
                frame_samples,
                signature: [0u8; 64],
            };
            ack.signature = rt.identity.sign(&ack.signing_payload(&hello.client_nonce));
            let _ = socket.send_to(&ack.encode(), src);

            *encoder = build_encoder(active_codec, wifi_bitrate_bps);
            opus_accum.clear();

            info!(
                "Authenticated '{}' at {src} via {:?} using {:?} ({} samples/frame)",
                client_name, transport, active_codec, frame_samples
            );

            *session = Some(ActiveSession {
                session_id,
                client_name,
                addr: src,
                transport,
                codec: active_codec,
                frame_samples,
                cipher,
                seq: 0,
                last_rx: Instant::now(),
                last_dtx_marker: Instant::now(),
                packets_sent: 0,
                client_buffer_ms: 0,
                client_lost_packets: 0,
            });
        }

        PacketType::Keepalive => {
            let Ok(ka) = KeepalivePacket::decode(data) else {
                return;
            };
            if let Some(ref mut sess) = session {
                if sess.session_id == ka.session_id {
                    sess.last_rx = Instant::now();
                    sess.client_buffer_ms = ka.buffer_ms;
                    sess.client_lost_packets = ka.lost_packets;

                    // Seamless address update (e.g., NAT/interface shift)
                    if sess.addr != src {
                        let new_usb = is_peer_on_usb_rndis(src.ip())
                            || ka.transport_kind == TransportKind::UsbRndis;
                        sess.addr = src;
                        sess.transport = if new_usb {
                            TransportKind::UsbRndis
                        } else {
                            TransportKind::WifiLan
                        };
                        info!("Seamless peer route shift -> {} ({:?})", src, sess.transport);
                    }

                    if !ka.is_pong {
                        let pong = KeepalivePacket {
                            session_id: sess.session_id,
                            is_pong: true,
                            transport_kind: sess.transport,
                            timestamp_us: ka.timestamp_us,
                            buffer_ms: 0,
                            lost_packets: 0,
                        };
                        let _ = socket.send_to(&pong.encode(), src);
                    }
                }
            }
        }

        PacketType::Disconnect => {
            let Ok(disc) = DisconnectPacket::decode(data) else {
                return;
            };
            if let Some(ref sess) = session {
                if sess.session_id == disc.session_id {
                    info!("Client '{}' disconnected cleanly", sess.client_name);
                    *session = None;
                }
            }
        }

        _ => {}
    }
}

fn make_reject_hello_ack(
    identity: &DeviceIdentity,
    status: u8,
    client_nonce: &[u8; 16],
) -> HelloAckPacket {
    let mut ack = HelloAckPacket {
        status,
        server_device_id: identity.device_id(),
        server_x25519_pk: [0u8; 32],
        server_nonce: [0u8; 16],
        session_id: 0,
        active_codec: CodecId::Opus,
        transport_kind: TransportKind::WifiLan,
        sample_rate: SAMPLE_RATE,
        frame_samples: WIFI_OPUS_FRAME_SAMPLES,
        signature: [0u8; 64],
    };
    ack.signature = identity.sign(&ack.signing_payload(client_nonce));
    ack
}
