//! Core platform-independent Android receiver engine (100% Rust, zero GC).
//!
//! Runs a dedicated UDP network + decode thread feeding a lock-free SPSC `ringbuf`
//! that is drained directly by Android 10's real-time AAudio callback thread.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use log::{debug, info, warn};
use rand::RngCore;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::HeapRb;
use serde::{Deserialize, Serialize};
use soundbridge_codec::AudioDecoder;
use soundbridge_protocol::crypto::{compute_pin_proof, random_nonce_16};
use soundbridge_protocol::packet::peek_packet_type;
use soundbridge_protocol::{
    AdaptiveJitterBuffer, CodecId, DeviceIdentity, DisconnectPacket, DriftResampler,
    EphemeralKeyPair, HelloAckPacket, HelloPacket, KeepalivePacket, PacketType, PairRequestPacket,
    PairResponsePacket, PopOutcome, ProbeAckPacket, ProbePacket, SessionCipher, SoftLimiter,
    TransportKind, CHANNELS, MAX_AUDIO_PAYLOAD, MAX_UDP_PACKET_SIZE, SAMPLE_RATE,
    WIFI_OPUS_FRAME_SAMPLES,
};

/// Result of a fast zero-polling direct probe (`Probe` -> `ProbeAck`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeResult {
    pub host: String,
    pub port: u16,
    pub server_name: String,
    pub server_device_id_hex: String,
    pub server_public_key_hex: String,
    pub is_usb: bool,
    pub is_paired: bool,
    pub rtt_ms: f32,
}

/// Result of one-time TOFU pairing (`PairRequest` -> `PairResponse`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairResult {
    pub ok: bool,
    pub error: String,
    pub server_name: String,
    pub server_device_id_hex: String,
    pub server_public_key_hex: String,
}

/// Live telemetry snapshot returned as JSON to the thin Kotlin UI.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EngineStats {
    pub state: String,
    pub server_addr: String,
    pub transport: String,
    pub codec: String,
    pub sample_rate: u32,
    pub rtt_ms: f32,
    pub buffer_ms: u16,
    pub target_buffer_ms: u16,
    pub jitter_ms: f32,
    pub packets_received: u64,
    pub packets_lost: u64,
    pub underruns: u64,
    pub drift_ratio: f32,
    pub dtx_silent: bool,
    pub last_error: String,
}

#[derive(Debug, Clone)]
pub struct ConnectConfig {
    pub host: String,
    pub port: u16,
    pub client_seed_hex: String,
    pub server_public_key_hex: String,
    pub is_usb: bool,
    pub prefer_pcm_on_usb: bool,
    pub min_buffer_ms: f32,
    pub soft_limiter_enabled: bool,
}

/// Lock-free consumer handle drained inside Android AAudio's real-time callback.
pub struct AudioPlaybackConsumer {
    cons: ringbuf::HeapCons<f32>,
    volume_bits: Arc<AtomicU32>,
    muted: Arc<AtomicBool>,
    output_sample_rate: u32,
    resample_ratio: f64,
    resample_phase: f64,
    prev_l: f32,
    prev_r: f32,
    cur_l: f32,
    cur_r: f32,
    primed_sample: bool,
}

impl AudioPlaybackConsumer {
    /// Fill `out_interleaved` stereo `f32` frames inside a real-time audio callback (ZERO allocations, ZERO locks!).
    pub fn fill_stereo_f32(&mut self, out_interleaved: &mut [f32]) {
        if self.muted.load(Ordering::Relaxed) {
            // Drain ring buffer at nominal rate so latency doesn't accumulate while muted
            let drain_samples = ((out_interleaved.len() as f64) * self.resample_ratio) as usize;
            let mut discard = [0.0f32; 256];
            let mut left = drain_samples.min(self.cons.occupied_len());
            while left > 0 {
                let n = left.min(discard.len());
                let popped = self.cons.pop_slice(&mut discard[..n]);
                if popped == 0 {
                    break;
                }
                left -= popped;
            }
            out_interleaved.fill(0.0);
            return;
        }

        let gain = f32::from_bits(self.volume_bits.load(Ordering::Relaxed)).clamp(0.0, 2.0);

        // Fast path: Android device native sample rate == 48,000 Hz (most Snapdragon 665 fast paths!)
        if self.output_sample_rate == SAMPLE_RATE {
            let n = self.cons.pop_slice(out_interleaved);
            if n < out_interleaved.len() {
                // Smooth fade-out on partial underrun to avoid harsh clicks
                if n >= 2 {
                    let last_l = out_interleaved[n - 2];
                    let last_r = out_interleaved[n - 1];
                    let tail = &mut out_interleaved[n..];
                    let frames = tail.len() / 2;
                    for f in 0..frames {
                        let decay = (1.0 - (f as f32 / (frames.max(1) as f32))).max(0.0) * 0.5;
                        tail[f * 2] = last_l * decay;
                        tail[f * 2 + 1] = last_r * decay;
                    }
                } else {
                    out_interleaved[n..].fill(0.0);
                }
            }
            if (gain - 1.0).abs() > 1e-4 {
                for s in out_interleaved.iter_mut() {
                    *s = (*s * gain).clamp(-0.99, 0.99);
                }
            }
            return;
        }

        // General path: hardware native rate differs from 48 kHz (e.g., 44.1 kHz) -> zero-alloc linear resample
        let out_frames = out_interleaved.len() / 2;
        for f in 0..out_frames {
            while !self.primed_sample || self.resample_phase >= 1.0 {
                let mut pair = [0.0f32; 2];
                if self.cons.pop_slice(&mut pair) == 2 {
                    self.prev_l = self.cur_l;
                    self.prev_r = self.cur_r;
                    self.cur_l = pair[0];
                    self.cur_r = pair[1];
                    if !self.primed_sample {
                        self.prev_l = self.cur_l;
                        self.prev_r = self.cur_r;
                        self.primed_sample = true;
                    } else {
                        self.resample_phase -= 1.0;
                    }
                } else {
                    // Underrun -> gentle decay to zero
                    self.prev_l *= 0.9;
                    self.prev_r *= 0.9;
                    self.cur_l *= 0.9;
                    self.cur_r *= 0.9;
                    self.resample_phase = 0.0;
                    break;
                }
            }
            let frac = self.resample_phase as f32;
            let l = self.prev_l + (self.cur_l - self.prev_l) * frac;
            let r = self.prev_r + (self.cur_r - self.prev_r) * frac;
            out_interleaved[f * 2] = (l * gain).clamp(-0.99, 0.99);
            out_interleaved[f * 2 + 1] = (r * gain).clamp(-0.99, 0.99);
            self.resample_phase += self.resample_ratio;
        }
    }

    pub fn set_output_sample_rate(&mut self, hw_rate: u32) {
        self.output_sample_rate = hw_rate.max(8_000);
        self.resample_ratio = (SAMPLE_RATE as f64) / (self.output_sample_rate as f64);
    }
}

/// Generate a fresh Ed25519 client seed hex string (called once by Android PrefsStore).
pub fn generate_identity_seed_hex() -> String {
    let id = DeviceIdentity::generate();
    hex::encode(id.seed_bytes())
}

/// Derive hex Device ID from stored seed hex.
pub fn derive_device_id_hex(seed_hex: &str) -> String {
    let id = parse_identity(seed_hex);
    id.device_id_hex()
}

fn parse_identity(seed_hex: &str) -> DeviceIdentity {
    let bytes = hex::decode(seed_hex.trim()).unwrap_or_default();
    if bytes.len() == 32 {
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&bytes);
        DeviceIdentity::from_seed(seed)
    } else {
        DeviceIdentity::generate()
    }
}

fn parse_pk32(pk_hex: &str) -> Option<[u8; 32]> {
    let bytes = hex::decode(pk_hex.trim()).ok()?;
    if bytes.len() != 32 {
        return None;
    }
    let mut pk = [0u8; 32];
    pk.copy_from_slice(&bytes);
    Some(pk)
}

/// Single-shot zero-polling UDP probe (`< 5ms` on LAN/USB) to check if a server is alive.
pub fn probe_server(
    host: &str,
    port: u16,
    client_seed_hex: &str,
    timeout_ms: u64,
) -> Option<ProbeResult> {
    let identity = parse_identity(client_seed_hex);
    let target = format!("{host}:{port}");
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    let _ = sock.set_broadcast(true);
    sock.set_read_timeout(Some(Duration::from_millis(timeout_ms.clamp(50, 3000))))
        .ok()?;

    let nonce = rand::rngs::OsRng.next_u64();
    let probe = ProbePacket {
        client_device_id: identity.device_id(),
        nonce,
    };
    let start = Instant::now();
    sock.send_to(&probe.encode(), &target).ok()?;

    let mut buf = [0u8; MAX_UDP_PACKET_SIZE];
    let (n, src) = sock.recv_from(&mut buf).ok()?;
    if peek_packet_type(&buf[..n]).ok()? != PacketType::ProbeAck {
        return None;
    }
    let ack = ProbeAckPacket::decode(&buf[..n]).ok()?;
    if ack.nonce != nonce {
        return None;
    }

    Some(ProbeResult {
        host: src.ip().to_string(),
        port: ack.udp_port,
        server_name: ack.server_name,
        server_device_id_hex: hex::encode(ack.server_device_id),
        server_public_key_hex: hex::encode(ack.server_public_key),
        is_usb: ack.is_usb,
        is_paired: ack.is_paired,
        rtt_ms: start.elapsed().as_secs_f32() * 1000.0,
    })
}

/// Complete One-Time TOFU Pairing with the desktop server using the 6-digit PIN (or QR URI data).
pub fn pair_with_server(
    host: &str,
    port: u16,
    pin: &str,
    expected_server_pk_hex: Option<&str>,
    client_seed_hex: &str,
    client_name: &str,
) -> PairResult {
    let identity = parse_identity(client_seed_hex);

    // 1. Obtain server public key either from QR payload or fast Probe
    let server_pk = if let Some(pk_hex) = expected_server_pk_hex.filter(|s| !s.trim().is_empty()) {
        match parse_pk32(pk_hex) {
            Some(pk) => pk,
            None => {
                return PairResult {
                    ok: false,
                    error: "Invalid server public key format".to_string(),
                    server_name: String::new(),
                    server_device_id_hex: String::new(),
                    server_public_key_hex: String::new(),
                };
            }
        }
    } else {
        match probe_server(host, port, client_seed_hex, 1500) {
            Some(p) => match parse_pk32(&p.server_public_key_hex) {
                Some(pk) => pk,
                None => {
                    return PairResult {
                        ok: false,
                        error: "Server returned invalid key".to_string(),
                        server_name: String::new(),
                        server_device_id_hex: String::new(),
                        server_public_key_hex: String::new(),
                    };
                }
            },
            None => {
                return PairResult {
                    ok: false,
                    error: format!("Tidak dapat menghubungi laptop di {host}:{port}"),
                    server_name: String::new(),
                    server_device_id_hex: String::new(),
                    server_public_key_hex: String::new(),
                };
            }
        }
    };

    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
        return PairResult {
            ok: false,
            error: "Failed to bind UDP socket".to_string(),
            server_name: String::new(),
            server_device_id_hex: String::new(),
            server_public_key_hex: String::new(),
        };
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(2500)));

    let client_pk = identity.public_key_bytes();
    let pin_proof = compute_pin_proof(pin, &client_pk, &server_pk);
    let req = PairRequestPacket {
        client_device_id: identity.device_id(),
        client_ed25519_pk: client_pk,
        pin_proof,
        client_name: client_name.to_string(),
    };

    let target = format!("{host}:{port}");
    if let Err(e) = sock.send_to(&req.encode(), &target) {
        return PairResult {
            ok: false,
            error: format!("Send failed: {e}"),
            server_name: String::new(),
            server_device_id_hex: String::new(),
            server_public_key_hex: String::new(),
        };
    }

    let mut buf = [0u8; MAX_UDP_PACKET_SIZE];
    let Ok((n, _)) = sock.recv_from(&mut buf) else {
        return PairResult {
            ok: false,
            error: "Timeout menunggu respons pairing dari laptop".to_string(),
            server_name: String::new(),
            server_device_id_hex: String::new(),
            server_public_key_hex: String::new(),
        };
    };

    let Ok(resp) = PairResponsePacket::decode(&buf[..n]) else {
        return PairResult {
            ok: false,
            error: "Invalid pairing response packet".to_string(),
            server_name: String::new(),
            server_device_id_hex: String::new(),
            server_public_key_hex: String::new(),
        };
    };

    // Verify server Ed25519 signature over pairing outcome
    let mut sig_msg = Vec::with_capacity(49);
    sig_msg.push(resp.status);
    sig_msg.extend_from_slice(&identity.device_id());
    sig_msg.extend_from_slice(&resp.server_ed25519_pk);
    if DeviceIdentity::verify(&resp.server_ed25519_pk, &sig_msg, &resp.signature).is_err() {
        return PairResult {
            ok: false,
            error: "Server Ed25519 signature verification failed".to_string(),
            server_name: String::new(),
            server_device_id_hex: String::new(),
            server_public_key_hex: String::new(),
        };
    }

    match resp.status {
        PairResponsePacket::STATUS_OK => PairResult {
            ok: true,
            error: String::new(),
            server_name: resp.server_name,
            server_device_id_hex: hex::encode(resp.server_device_id),
            server_public_key_hex: hex::encode(resp.server_ed25519_pk),
        },
        PairResponsePacket::STATUS_BAD_PIN => PairResult {
            ok: false,
            error: "PIN salah — cek PIN 6 digit di dashboard laptop".to_string(),
            server_name: String::new(),
            server_device_id_hex: String::new(),
            server_public_key_hex: String::new(),
        },
        _ => PairResult {
            ok: false,
            error: "Jendela pairing di laptop sedang tertutup. Klik 'Open Pairing QR / PIN' dulu."
                .to_string(),
            server_name: String::new(),
            server_device_id_hex: String::new(),
            server_public_key_hex: String::new(),
        },
    }
}

/// Active streaming receiver session (network thread + shared lock-free audio ring buffer).
pub struct ReceiverSession {
    stop_flag: Arc<AtomicBool>,
    stats: Arc<Mutex<EngineStats>>,
    volume_bits: Arc<AtomicU32>,
    muted: Arc<AtomicBool>,
    min_buffer_ms_bits: Arc<AtomicU32>,
    net_thread: Option<JoinHandle<()>>,
}

impl ReceiverSession {
    /// Start the receiver engine and return both the session controller and the lock-free audio consumer.
    pub fn start(cfg: ConnectConfig) -> (Self, AudioPlaybackConsumer) {
        // ~180 ms stereo f32 SPSC ring buffer (48000 * 2 * 0.18 = 17,280 floats -> 69 KB static)
        let rb = HeapRb::<f32>::new(18_432);
        let (prod, cons) = rb.split();

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Mutex::new(EngineStats {
            state: "Connecting".to_string(),
            server_addr: format!("{}:{}", cfg.host, cfg.port),
            ..Default::default()
        }));
        let volume_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let muted = Arc::new(AtomicBool::new(false));
        let min_buffer_ms_bits = Arc::new(AtomicU32::new(cfg.min_buffer_ms.to_bits()));

        let consumer = AudioPlaybackConsumer {
            cons,
            volume_bits: Arc::clone(&volume_bits),
            muted: Arc::clone(&muted),
            output_sample_rate: SAMPLE_RATE,
            resample_ratio: 1.0,
            resample_phase: 0.0,
            prev_l: 0.0,
            prev_r: 0.0,
            cur_l: 0.0,
            cur_r: 0.0,
            primed_sample: false,
        };

        let s_stop = Arc::clone(&stop_flag);
        let s_stats = Arc::clone(&stats);
        let s_min_buf = Arc::clone(&min_buffer_ms_bits);

        let handle = thread::Builder::new()
            .name("soundbridge-rx".to_string())
            .spawn(move || {
                run_receiver_loop(cfg, prod, s_stop, s_stats, s_min_buf);
            })
            .expect("failed to spawn receiver thread");

        let sess = Self {
            stop_flag,
            stats,
            volume_bits,
            muted,
            min_buffer_ms_bits,
            net_thread: Some(handle),
        };
        (sess, consumer)
    }

    pub fn set_volume(&self, gain: f32) {
        self.volume_bits
            .store(gain.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
    }

    pub fn set_muted(&self, mute: bool) {
        self.muted.store(mute, Ordering::Relaxed);
    }

    pub fn set_min_buffer_ms(&self, ms: f32) {
        self.min_buffer_ms_bits
            .store(ms.clamp(5.0, 100.0).to_bits(), Ordering::Relaxed);
    }

    pub fn stats_snapshot(&self) -> EngineStats {
        self.stats
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.net_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for ReceiverSession {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_receiver_loop(
    cfg: ConnectConfig,
    mut prod: ringbuf::HeapProd<f32>,
    stop: Arc<AtomicBool>,
    stats: Arc<Mutex<EngineStats>>,
    min_buf_bits: Arc<AtomicU32>,
) {
    let identity = parse_identity(&cfg.client_seed_hex);
    let Some(server_pk) = parse_pk32(&cfg.server_public_key_hex) else {
        set_error(&stats, "Server belum di-pair (public key kosong)");
        return;
    };

    let Ok(target_addr) = format!("{}:{}", cfg.host, cfg.port).parse::<SocketAddr>() else {
        set_error(&stats, "Alamat IP server tidak valid");
        return;
    };

    let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
        set_error(&stats, "Gagal membuka socket UDP");
        return;
    };
    let _ = socket.set_read_timeout(Some(Duration::from_millis(20)));

    let mut decoder = match AudioDecoder::new(SAMPLE_RATE, CHANNELS) {
        Ok(d) => d,
        Err(e) => {
            set_error(&stats, &format!("Decoder init gagal: {e}"));
            return;
        }
    };
    let mut drift_resampler = DriftResampler::new();
    let mut soft_limiter = SoftLimiter::new(SAMPLE_RATE);
    soft_limiter.set_enabled(cfg.soft_limiter_enabled);

    let transport_hint = if cfg.is_usb {
        TransportKind::UsbRndis
    } else {
        TransportKind::WifiLan
    };
    let preferred_codec = if cfg.is_usb && cfg.prefer_pcm_on_usb {
        CodecId::Pcm16
    } else {
        CodecId::Opus
    };

    // Outer reconnect loop so transient Wi-Fi blips recover automatically without user intervention
    while !stop.load(Ordering::Acquire) {
        update_state(&stats, "Authenticating");

        let handshake = perform_hello_handshake(
            &socket,
            target_addr,
            &identity,
            &server_pk,
            preferred_codec,
            transport_hint,
            &stop,
        );

        let (session_id, cipher, active_codec, active_transport, frame_samples) = match handshake {
            Ok(v) => v,
            Err(err) => {
                set_error(&stats, &err);
                for _ in 0..15 {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                continue;
            }
        };

        info!(
            "SoundBridge session {session_id:#x} established: {:?} / {:?} ({frame_samples} samples/frame)",
            active_transport, active_codec
        );

        let mut jb = AdaptiveJitterBuffer::new(active_transport, frame_samples, SAMPLE_RATE);
        jb.set_manual_min_ms(f32::from_bits(min_buf_bits.load(Ordering::Relaxed)));
        drift_resampler.reset();

        let epoch = Instant::now();
        let frame_dur = Duration::from_secs_f64(frame_samples as f64 / SAMPLE_RATE as f64);
        let mut next_play_tick = Instant::now() + frame_dur;
        let mut last_keepalive_tx = Instant::now();
        let mut last_packet_rx = Instant::now();
        let mut last_stats_publish = Instant::now();
        let mut rtt_ms: f32 = 0.0;
        let mut dtx_silent = false;

        let mut rx_buf = [0u8; MAX_UDP_PACKET_SIZE];
        let mut plain_buf = [0u8; MAX_AUDIO_PAYLOAD];
        let mut decoded_f32 = vec![0.0f32; (WIFI_OPUS_FRAME_SAMPLES as usize) * (CHANNELS as usize) * 2];
        let mut resampled_f32 = vec![0.0f32; (WIFI_OPUS_FRAME_SAMPLES as usize) * (CHANNELS as usize) * 2 + 64];

        // Clear any stale error and mark Connected
        if let Ok(mut st) = stats.lock() {
            st.state = "Connected".to_string();
            st.last_error.clear();
            st.transport = match active_transport {
                TransportKind::UsbRndis => "USB RNDIS".to_string(),
                TransportKind::WifiLan => "Wi-Fi LAN".to_string(),
            };
            st.codec = match active_codec {
                CodecId::Pcm16 => "Raw PCM16 (5ms)".to_string(),
                CodecId::Opus => "Opus NEON (10ms)".to_string(),
                CodecId::Silence => "DTX".to_string(),
            };
            st.sample_rate = SAMPLE_RATE;
        }

        // Switch socket to short timeout (~3ms) for tight pacing
        let _ = socket.set_read_timeout(Some(Duration::from_millis(3)));

        while !stop.load(Ordering::Acquire) {
            // Apply live manual buffer slider if changed
            jb.set_manual_min_ms(f32::from_bits(min_buf_bits.load(Ordering::Relaxed)));

            // 1. Receive all waiting UDP packets
            match socket.recv_from(&mut rx_buf) {
                Ok((n, _src)) => {
                    let now_us = epoch.elapsed().as_micros() as u64;
                    if let Ok(ptype) = peek_packet_type(&rx_buf[..n]) {
                        match ptype {
                            PacketType::AudioFrame => {
                                if let Ok((hdr, plen)) = cipher.decrypt_audio(&rx_buf[..n], &mut plain_buf) {
                                    if hdr.session_id == session_id {
                                        last_packet_rx = Instant::now();
                                        dtx_silent = hdr.codec == CodecId::Silence;
                                        if hdr.codec != CodecId::Silence {
                                            jb.push(hdr.seq, hdr.codec, hdr.frame_samples, &plain_buf[..plen], now_us);
                                        }
                                    }
                                }
                            }
                            PacketType::Keepalive => {
                                if let Ok(ka) = KeepalivePacket::decode(&rx_buf[..n]) {
                                    if ka.session_id == session_id && ka.is_pong {
                                        last_packet_rx = Instant::now();
                                        let elapsed_us = now_us.saturating_sub(ka.timestamp_us);
                                        let sample_rtt = (elapsed_us as f32) / 1000.0;
                                        rtt_ms = if rtt_ms <= 0.01 {
                                            sample_rtt
                                        } else {
                                            rtt_ms * 0.8 + sample_rtt * 0.2
                                        };
                                    }
                                }
                            }
                            PacketType::Disconnect => {
                                if let Ok(d) = DisconnectPacket::decode(&rx_buf[..n]) {
                                    if d.session_id == session_id {
                                        info!("Server sent Disconnect");
                                        break;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Err(_) => {}
            }

            // 2. Pace decoded frames steadily into lock-free ringbuf for AAudio callback
            let now = Instant::now();
            if now >= next_play_tick {
                // Prevent runaway catch-up if OS paused thread
                if now.duration_since(next_play_tick) > Duration::from_millis(80) {
                    next_play_tick = now;
                }
                next_play_tick += frame_dur;

                if !dtx_silent {
                    let drift = jb.drift_ratio();
                    let decoded_samples = match jb.pop() {
                        PopOutcome::Frame {
                            codec,
                            frame_samples: fs,
                            payload,
                            ..
                        } => decoder
                            .decode(codec, payload, fs as usize, &mut decoded_f32)
                            .unwrap_or(0),
                        PopOutcome::MissingPlc => decoder
                            .decode_plc(active_codec, frame_samples as usize, &mut decoded_f32)
                            .unwrap_or(0),
                        PopOutcome::Priming => 0,
                    };

                    if decoded_samples > 0 {
                        let out_n = drift_resampler.process_stereo(
                            &decoded_f32[..decoded_samples],
                            drift,
                            &mut resampled_f32,
                        );
                        soft_limiter.process_stereo_in_place(&mut resampled_f32[..out_n]);

                        // Keep ring buffer lean: if ringbuf already exceeds ~60 ms, trim excess
                        let max_ring_samples = (SAMPLE_RATE as usize * 2) * 60 / 1000;
                        if prod.occupied_len() < max_ring_samples {
                            prod.push_slice(&resampled_f32[..out_n]);
                        }
                    }
                }
            }

            // 3. Send keepalive + telemetry every 1.5 seconds
            if last_keepalive_tx.elapsed() >= Duration::from_millis(1500) {
                last_keepalive_tx = Instant::now();
                let snap = jb.snapshot();
                let ka = KeepalivePacket {
                    session_id,
                    is_pong: false,
                    transport_kind: active_transport,
                    timestamp_us: epoch.elapsed().as_micros() as u64,
                    buffer_ms: snap.buffer_ms,
                    lost_packets: snap.packets_lost as u32,
                };
                let _ = socket.send_to(&ka.encode(), target_addr);
            }

            // 4. Publish telemetry to Kotlin UI every 300 ms
            if last_stats_publish.elapsed() >= Duration::from_millis(300) {
                last_stats_publish = Instant::now();
                let snap = jb.snapshot();
                if let Ok(mut st) = stats.lock() {
                    st.rtt_ms = rtt_ms;
                    st.buffer_ms = snap.buffer_ms;
                    st.target_buffer_ms = snap.target_ms;
                    st.jitter_ms = snap.jitter_ms;
                    st.packets_received = snap.packets_received;
                    st.packets_lost = snap.packets_lost;
                    st.underruns = snap.underruns;
                    st.drift_ratio = snap.drift_ratio;
                    st.dtx_silent = dtx_silent;
                }
            }

            // 5. Connection watchdog (8s without any packet or keepalive pong -> re-authenticate)
            if last_packet_rx.elapsed() > Duration::from_secs(8) {
                warn!("Connection lost (8s silence from server), reconnecting...");
                break;
            }
        }

        // Send graceful disconnect if user requested stop
        if stop.load(Ordering::Acquire) {
            let snap = jb.snapshot();
            if let Ok(mut st) = stats.lock() {
                st.rtt_ms = rtt_ms;
                st.buffer_ms = snap.buffer_ms;
                st.target_buffer_ms = snap.target_ms;
                st.jitter_ms = snap.jitter_ms;
                st.packets_received = snap.packets_received;
                st.packets_lost = snap.packets_lost;
                st.underruns = snap.underruns;
                st.drift_ratio = snap.drift_ratio;
                st.dtx_silent = dtx_silent;
            }
            let disc = DisconnectPacket {
                session_id,
                reason: 0,
            };
            let _ = socket.send_to(&disc.encode(), target_addr);
            update_state(&stats, "Disconnected");
            return;
        }
    }
}

fn perform_hello_handshake(
    socket: &UdpSocket,
    target_addr: SocketAddr,
    identity: &DeviceIdentity,
    server_pk: &[u8; 32],
    preferred_codec: CodecId,
    transport_hint: TransportKind,
    stop: &Arc<AtomicBool>,
) -> Result<(u32, SessionCipher, CodecId, TransportKind, u16), String> {
    let client_eph = EphemeralKeyPair::generate();
    let client_nonce = random_nonce_16();
    let mut hello = HelloPacket {
        client_device_id: identity.device_id(),
        client_x25519_pk: client_eph.public_bytes(),
        client_nonce,
        preferred_codec,
        transport_hint,
        signature: [0u8; 64],
    };
    hello.signature = identity.sign(&hello.signing_payload());

    let encoded = hello.encode();
    let _ = socket.set_read_timeout(Some(Duration::from_millis(300)));
    let mut buf = [0u8; MAX_UDP_PACKET_SIZE];

    for attempt in 0..4 {
        if stop.load(Ordering::Acquire) {
            return Err("Stopped".to_string());
        }
        debug!("Sending Hello attempt {} to {}", attempt + 1, target_addr);
        socket
            .send_to(&encoded, target_addr)
            .map_err(|e| format!("UDP send gagal: {e}"))?;

        if let Ok((n, _)) = socket.recv_from(&mut buf) {
            if let Ok(PacketType::HelloAck) = peek_packet_type(&buf[..n]) {
                let ack = HelloAckPacket::decode(&buf[..n])
                    .map_err(|e| format!("HelloAck korup: {e}"))?;

                DeviceIdentity::verify(
                    server_pk,
                    &ack.signing_payload(&client_nonce),
                    &ack.signature,
                )
                .map_err(|_| "Verifikasi tanda tangan server gagal (kunci tidak cocok)".to_string())?;

                if ack.status != HelloAckPacket::STATUS_OK {
                    return Err(match ack.status {
                        HelloAckPacket::STATUS_UNTRUSTED => {
                            "Perangkat belum dipercaya oleh laptop — lakukan Pairing ulang."
                                .to_string()
                        }
                        _ => format!("Autentikasi ditolak (kode {})", ack.status),
                    });
                }

                let cipher = client_eph.derive_cipher(
                    &ack.server_x25519_pk,
                    &client_nonce,
                    &ack.server_nonce,
                );
                return Ok((
                    ack.session_id,
                    cipher,
                    ack.active_codec,
                    ack.transport_kind,
                    ack.frame_samples,
                ));
            }
        }
    }
    Err(format!("Laptop tidak merespons di {target_addr}"))
}

fn update_state(stats: &Arc<Mutex<EngineStats>>, state: &str) {
    if let Ok(mut st) = stats.lock() {
        st.state = state.to_string();
    }
}

fn set_error(stats: &Arc<Mutex<EngineStats>>, msg: &str) {
    if let Ok(mut st) = stats.lock() {
        st.state = "Error".to_string();
        st.last_error = msg.to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_generation_and_derivation_is_deterministic() {
        let seed = generate_identity_seed_hex();
        assert_eq!(seed.len(), 64);
        let id1 = derive_device_id_hex(&seed);
        let id2 = derive_device_id_hex(&seed);
        assert_eq!(id1, id2);
        assert_eq!(id1.len(), 32);
    }

    #[test]
    fn playback_consumer_drains_and_resamples_cleanly() {
        let rb = HeapRb::<f32>::new(4096);
        let (mut prod, cons) = rb.split();
        let mut consumer = AudioPlaybackConsumer {
            cons,
            volume_bits: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            muted: Arc::new(AtomicBool::new(false)),
            output_sample_rate: 48_000,
            resample_ratio: 1.0,
            resample_phase: 0.0,
            prev_l: 0.0,
            prev_r: 0.0,
            cur_l: 0.0,
            cur_r: 0.0,
            primed_sample: false,
        };
        let src = vec![0.25f32; 480];
        prod.push_slice(&src);
        let mut out = vec![0.0f32; 480];
        consumer.fill_stereo_f32(&mut out);
        assert!((out[0] - 0.25).abs() < 1e-5);
        assert!((out[479] - 0.25).abs() < 1e-5);

        // Also test 44.1 kHz hardware resample path
        consumer.set_output_sample_rate(44_100);
        prod.push_slice(&src);
        let mut out44 = vec![0.0f32; 400];
        consumer.fill_stereo_f32(&mut out44);
        assert!(out44.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn end_to_end_udp_pairing_auth_and_opus_audio_stream() {
        use soundbridge_codec::{AudioEncoder, EncoderConfig};
        use soundbridge_protocol::packet::audio_flags;
        use soundbridge_protocol::AudioHeader;

        let server_id = DeviceIdentity::generate();
        let server_pk_hex = hex::encode(server_id.public_key_bytes());
        let client_seed_hex = generate_identity_seed_hex();
        let pin = "482910";

        let server_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let server_port = server_sock.local_addr().unwrap().port();
        server_sock
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();

        let srv_identity = server_id.clone();
        let srv_handle = thread::spawn(move || {
            let mut buf = [0u8; MAX_UDP_PACKET_SIZE];

            // 1. Handle PairRequest
            let (n, src) = server_sock.recv_from(&mut buf).unwrap();
            assert_eq!(peek_packet_type(&buf[..n]).unwrap(), PacketType::PairRequest);
            let req = PairRequestPacket::decode(&buf[..n]).unwrap();
            let expected = compute_pin_proof(pin, &req.client_ed25519_pk, &srv_identity.public_key_bytes());
            assert_eq!(expected, req.pin_proof);
            let trusted_client_pk = req.client_ed25519_pk;

            let mut sig_msg = Vec::new();
            sig_msg.push(PairResponsePacket::STATUS_OK);
            sig_msg.extend_from_slice(&req.client_device_id);
            sig_msg.extend_from_slice(&srv_identity.public_key_bytes());
            let resp = PairResponsePacket {
                status: PairResponsePacket::STATUS_OK,
                server_device_id: srv_identity.device_id(),
                server_ed25519_pk: srv_identity.public_key_bytes(),
                signature: srv_identity.sign(&sig_msg),
                server_name: "TestLaptop".to_string(),
            };
            server_sock.send_to(&resp.encode(), src).unwrap();

            // 2. Handle Hello -> HelloAck
            let (n, src) = server_sock.recv_from(&mut buf).unwrap();
            assert_eq!(peek_packet_type(&buf[..n]).unwrap(), PacketType::Hello);
            let hello = HelloPacket::decode(&buf[..n]).unwrap();
            DeviceIdentity::verify(&trusted_client_pk, &hello.signing_payload(), &hello.signature).unwrap();

            let s_eph = EphemeralKeyPair::generate();
            let s_nonce = random_nonce_16();
            let session_id = 777u32;
            let cipher = s_eph.derive_cipher(&hello.client_x25519_pk, &hello.client_nonce, &s_nonce);

            let mut ack = HelloAckPacket {
                status: HelloAckPacket::STATUS_OK,
                server_device_id: srv_identity.device_id(),
                server_x25519_pk: s_eph.public_bytes(),
                server_nonce: s_nonce,
                session_id,
                active_codec: CodecId::Opus,
                transport_kind: TransportKind::WifiLan,
                sample_rate: SAMPLE_RATE,
                frame_samples: WIFI_OPUS_FRAME_SAMPLES,
                signature: [0u8; 64],
            };
            ack.signature = srv_identity.sign(&ack.signing_payload(&hello.client_nonce));
            server_sock.send_to(&ack.encode(), src).unwrap();

            // 3. Stream 8 encrypted 10ms Opus frames (440 Hz tone)
            let mut enc = AudioEncoder::new(EncoderConfig::default()).unwrap();
            let mut pcm = vec![0.0f32; WIFI_OPUS_FRAME_SAMPLES as usize * 2];
            for i in 0..WIFI_OPUS_FRAME_SAMPLES as usize {
                let v = (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / 48_000.0).sin() * 0.6;
                pcm[i * 2] = v;
                pcm[i * 2 + 1] = v;
            }
            let mut enc_buf = [0u8; MAX_UDP_PACKET_SIZE];
            let mut wire_buf = [0u8; MAX_UDP_PACKET_SIZE];
            for seq in 0..15u32 {
                let elen = enc.encode(&pcm, WIFI_OPUS_FRAME_SAMPLES as usize, &mut enc_buf).unwrap();
                let hdr = AudioHeader {
                    session_id,
                    seq,
                    codec: CodecId::Opus,
                    flags: audio_flags::INBAND_FEC,
                    frame_samples: WIFI_OPUS_FRAME_SAMPLES,
                };
                let wlen = cipher.encrypt_audio(&hdr, &enc_buf[..elen], &mut wire_buf).unwrap();
                server_sock.send_to(&wire_buf[..wlen], src).unwrap();
                thread::sleep(Duration::from_millis(8));
            }
        });

        // Client pairs using TOFU PIN
        let pair_res = pair_with_server(
            "127.0.0.1",
            server_port,
            pin,
            Some(&server_pk_hex),
            &client_seed_hex,
            "Realme 5i",
        );
        assert!(pair_res.ok, "pairing failed: {}", pair_res.error);
        assert_eq!(pair_res.server_name, "TestLaptop");

        // Client connects & receives encrypted Opus audio into lock-free playback consumer
        let (mut sess, mut consumer) = ReceiverSession::start(ConnectConfig {
            host: "127.0.0.1".to_string(),
            port: server_port,
            client_seed_hex,
            server_public_key_hex: pair_res.server_public_key_hex,
            is_usb: false,
            prefer_pcm_on_usb: true,
            min_buffer_ms: 15.0,
            soft_limiter_enabled: true,
        });

        thread::sleep(Duration::from_millis(220));
        let mut played = vec![0.0f32; 960];
        consumer.fill_stereo_f32(&mut played);
        let energy: f32 = played.iter().map(|s| s * s).sum();
        let st_before_stop = sess.stats_snapshot();
        sess.stop();
        let st = sess.stats_snapshot();
        srv_handle.join().unwrap();

        assert_eq!(st_before_stop.state, "Connected");
        assert!(st.packets_received >= 10, "expected >=10 packets, got {}", st.packets_received);
        assert!(energy > 0.05, "expected decoded non-silent audio energy, got {energy}");
    }
}
