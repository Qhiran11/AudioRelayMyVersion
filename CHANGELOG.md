# Changelog

Seluruh perubahan penting pada proyek **SoundBridge** dicatat dalam file ini mengikuti format [Keep a Changelog](https://keepachangelog.com/id/1.1.0/).

## [1.0.0] - 2026-12-25

### Ditambahkan
- **Shared Core (`shared/protocol`, `shared/codec`):**
  - Wire protocol biner v1 dengan 16-byte header terautentikasi AEAD (`AudioHeader`).
  - Sistem autentikasi **One-Time Pairing (TOFU)** berbasis **Ed25519**, pertukaran kunci sesi **X25519 + HKDF-SHA256**, dan enkripsi **ChaCha20-Poly1305** tanpa alokasi memori per paket.
  - **Adaptive Jitter Buffer** *zero-allocation* dengan pemulihan paket hilang (PLC), reordering, dan estimasi rasio **Clock Drift Compensation**.
  - DSP real-time: **Soft Limiter** (-1.4 dBFS soft knee) untuk melindungi speaker mono HP, **DriftResampler** (±0.15%), dan **DTX Silence Detector**.
  - Codec ganda: **Raw PCM16 5 ms** (992B MTU-safe untuk USB RNDIS) dan **Pure-Rust Opus 10 ms** (`rusty-opus`, AVX2/NEON SIMD).
- **Windows Desktop Daemon (`desktop/`):**
  - **WASAPI Event-Driven Loopback** 48 kHz stereo float + **Silent Render Keepalive** (anti-stall tanpa Virtual Audio Driver) + pemulihan otomatis saat Sleep/Wake & pergantian perangkat audio.
  - **Unified Hybrid UDP Router** dengan deteksi otomatis adapter **USB Tethering (RNDIS)** dan seamless route handover.
  - **Passive mDNS Advertiser** (`_soundbridge._udp.local.`) tanpa polling.
  - **Windows System Tray** dengan Win32 `MsgWaitForMultipleObjects` (0% CPU idle), toggle **Auto-Start Registry (`HKCU`)**, dan **Localhost-Only Web UI** on-demand (`127.0.0.1:45881`) dengan SVG QR Code offline.
  - Helper **Proteksi Interface Metric 999** untuk USB RNDIS agar internet laptop tidak berpindah ke HP.
- **Android 10 Native App (`android/native-core`, `android/app`):**
  - Mesin native Rust (`libsoundbridge_core.so` `arm64-v8a`) dengan JNI bridge, lock-free SPSC `ringbuf`, dan output low-latency **AAudio (`libaaudio.so`)** + auto-recovery.
  - UI tipis **Kotlin XML Views** (tanpa Compose/Flutter), **ForegroundService (`mediaPlayback`)**, **`WIFI_MODE_FULL_LOW_LATENCY`** (Android 10 API 29), **Quick Settings Tile**, handler **bug headset disconnect Android 10**, deep-link QR pairing `soundbridge://pair`, **Zero-Polling 3-Stage Discovery**, dan panduan whitelist **Realme UI 1.0**.
- **Dokumentasi & Skrip:**
  - `README.md`, `docs/ARCHITECTURE.md`, `docs/PROTOCOL.md`, `docs/REALME_5I_GUIDE.md`, `docs/USB_RNDIS_GUIDE.md`, `scripts/build-desktop.ps1`, `scripts/build-android.ps1`, dan `scripts/protect-usb-metric.ps1`.
