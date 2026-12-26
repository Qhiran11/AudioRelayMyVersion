# Arsitektur Sistem SoundBridge

Dokumen ini menjelaskan arsitektur teknis end-to-end **SoundBridge**, sistem audio streaming berlatensi ultra-rendah dan hemat sumber daya yang dirancang khusus untuk memindahkan keluaran audio laptop Windows (speaker fisik mati sunyi) ke **Realme 5i (Android 10 / Realme UI 1.0, RAM 4 GB, Snapdragon 665 `arm64-v8a`)**.

---

## 1. Prinsip Desain Utama

1. **100% Lokal & Mandiri (Offline-Forever):** Tanpa server cloud, tanpa akun, tanpa layanan berbayar, dan tanpa permukaan serangan dari internet.
2. **Zero-GC Audio Data Plane:** Seluruh pipeline audio & jaringan di Android berjalan di **Native Rust (`.so`) + AAudio (`libaaudio.so`)** menggunakan ring buffer *lock-free* SPSC (`ringbuf`). JVM/Kotlin hanya mengatur lifecycle OS & UI XML tipis.
3. **Zero-Polling Background Discovery:** Tidak pernah melakukan *polling loop* atau broadcast terus-menerus di latar belakang. Laptop 100% pasif (~0% CPU saat standby), HP Android mati total (0% RAM/baterai) saat tidak dipakai.
4. **Unified Hybrid Transport (Bebas USB Debugging):** Satu protokol UDP biner tunggal berjalan di atas **USB Tethering (RNDIS)** (dengan proteksi Interface Metric `999` sehingga internet laptop tetap lewat Wi-Fi laptop) dan **Wi-Fi LAN** — 100% aman untuk aplikasi m-banking/sensitif tanpa Developer Options.
5. **Single Source of Truth (`shared/`):** Protokol biner, kriptografi TOFU, Adaptive Jitter Buffer, Clock Drift Resampler, Soft Limiter, dan Codec (Raw PCM16 & Pure-Rust Opus) dikompilasi dari crate Rust yang sama persis untuk Windows maupun Android.

---

## 2. Diagram Aliran Data & Threading Model

```mermaid
flowchart LR
    subgraph WIN["Laptop Windows (desktop/)"]
        T1["Thread 1: WASAPI Event-Driven Loopback (TIME_CRITICAL)"]
        T1K["Thread 1b: Silent Render Keepalive (Anti-Stall)"]
        T2["Thread 2: Unified UDP Transport + Soft Limiter + DTX + Encoder"]
        T3["Thread 3: Passive mDNS Advertiser"]
        T4["Thread 4: Localhost Web UI (127.0.0.1:45881 On-Demand)"]
        T5["Main Thread: Win32 System Tray (MsgWaitForMultipleObjects = 0% CPU)"]
        T1K -.-> T1
        T1 -->|"Bounded Channel (5ms f32 chunks)"| T2
        T5 -.-> T2
        T4 -.-> T2
    end

    subgraph NET["Jalur Hybrid (Unified Encrypted UDP :45880)"]
        U["Prioritas 1: USB Tethering RNDIS (PCM16 5ms / 992B MTU-safe)"]
        W["Prioritas 2: Wi-Fi LAN 2.4/5GHz (Opus 10ms / ~140B + PLC)"]
    end

    subgraph AND["HP Realme 5i - Android 10 (android/)"]
        N1["Native Thread: UDP Rx + ChaCha20 Decrypt + Adaptive Jitter Buffer + Decoder + Drift Comp"]
        RB["Lock-Free SPSC RingBuffer (69 KB static, 0 alloc)"]
        N2["Real-Time AAudio Callback Thread (libaaudio.so Fast-Path)"]
        KT["Thin Kotlin XML Shell + ForegroundService + WIFI_MODE_FULL_LOW_LATENCY + Headset Receiver"]
        N1 --> RB --> N2
        KT -.-> N1
        KT -.-> N2
    end

    T2 --> U --> N1
    T2 --> W --> N1
```

---

## 3. Penanganan Masalah Kritis Spesifik Platform

### A. Windows WASAPI Loopback pada Laptop dengan Speaker Rusak
- Karena driver speaker bawaan Windows masih sehat sementara speaker fisik mati sunyi, SoundBridge menangkap langsung dari *Default Playback Endpoint* via `AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM` pada format kanonik **48 kHz 32-bit Float Stereo**.
- **Anti Silence-Stall:** Sebuah *companion thread* membuka render stream beramplitudo nol (`0.0f32`) ke endpoint yang sama agar Windows Audio Engine tidak membekukan clock loopback saat tidak ada aplikasi yang memutar suara.
- **Auto-Recovery Harian:** `DeviceEventCallbacks` menangkap perubahan perangkat audio (mis. saat mencolok speaker eksternal) dan `WM_POWERBROADCAST` menangkap kebangkitan laptop dari *Sleep/Hibernate*, lalu merestart sesi WASAPI secara otomatis.

### B. Android 10 (API 29) & Realme 5i (Snapdragon 665, Realme UI 1.0)
- **Wi-Fi Power Save Mitigation:** Memanfaatkan `WifiManager.WIFI_MODE_FULL_LOW_LATENCY` (diperkenalkan tepat di Android 10 / API 29) saat layar menyala agar chipset Wi-Fi tidak tidur di antara beacon router, dan `WIFI_MODE_FULL_HIGH_PERF` + `PARTIAL_WAKE_LOCK` + `ForegroundService (mediaPlayback)` agar audio tetap mulus saat layar dimatikan.
- **Android 10 AAudio Headset Disconnect Bug:** Menggunakan `BroadcastReceiver` untuk `ACTION_HEADSET_PLUG` dan `ACTION_AUDIO_BECOMING_NOISY` guna merestart stream AAudio secara bersih setiap kali earphone 3.5 mm atau Bluetooth dipasang/dilepas.
- **Fast Mixer Hardware Path:** Stream AAudio meminta `AAUDIO_PERFORMANCE_MODE_LOW_LATENCY` dan `AAUDIO_SHARING_MODE_SHARED` (atau fallback aman) dengan sample rate `UNSPECIFIED` (0) agar masuk jalur *Fast Mixer* native Snapdragon 665, lalu consumer lock-free otomatis melakukan micro-resampling jika hardware native berjalan di 44.1 kHz.
- **Perlindungan Hardware Jangka Panjang:**
  - **Soft Limiter** (-1.4 dBFS soft knee) melindungi speaker mono Realme 5i dari clipping.
  - **DTX Silence Sleep** menghentikan paket audio setelah 2 detik hening untuk menghemat baterai 5.000 mAh dan menjaga suhu perangkat dingin.
  - **Clock Drift Compensation** (±0.15% fractional resampling) mencegah buffer *underrun*/*overrun* selama sesi 8–12 jam nonstop.

---

## 4. Target Budget Latensi & Sumber Daya

| Metrik | USB RNDIS (PCM16 5 ms) | Wi-Fi 2.4 GHz (Opus 10 ms) |
| :--- | :---: | :---: |
| WASAPI Loopback Capture | ~5–10 ms | ~10 ms |
| Codec Delay | **0 ms** | ~12.5 ms (10 ms frame + 2.5 ms CELT lookahead) |
| Transit Jaringan | ~1–2 ms | ~3–12 ms |
| Adaptive Jitter Buffer | ~10 ms (floor 5 ms) | ~28 ms (adaptif 15–120 ms) |
| Decode + AAudio Fast-Path | ~8–12 ms | ~10–14 ms |
| **Estimasi Total End-to-End** | **~24–34 ms** | **~63–76 ms** |

| Target Sumber Daya | Laptop Windows | Realme 5i (RAM 4 GB) |
| :--- | :---: | :---: |
| Ukuran Binary / APK | ~4–6 MB (`.exe` mandiri) | ~2–5 MB (`.apk` `arm64-v8a`) |
| Penggunaan RAM Aktif | < 12 MB (0 MB UI saat idle) | < 25 MB |
| Beban CPU saat Streaming | < 1% | ~2–4% (Snapdragon 665 NEON) |
| Beban CPU saat Standby / Mati | ~0.0% | **0%** (service mati total saat stop) |
