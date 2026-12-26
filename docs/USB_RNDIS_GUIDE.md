# Panduan Mode USB Tanpa USB Debugging (USB Tethering RNDIS)

SoundBridge menggunakan **USB Tethering (RNDIS)** untuk koneksi kabel USB sehingga kamu **TIDAK PERLU menyalakan Developer Options / USB Debugging** sama sekali. Semua aplikasi m-banking, e-wallet, dan aplikasi sensitif di Realme 5i tetap 100% aman dan berjalan normal.

---

## 1. Cara Menggunakan Jalur USB (Latensi ~20–30 ms, Raw PCM16)

1. Colokkan kabel data Micro-USB antara laptop Windows dan Realme 5i.
2. Pada notifikasi USB yang muncul di Realme 5i, pilih **Penambatan USB (USB Tethering)** — atau tekan tombol **USB Tethering** langsung di dalam aplikasi SoundBridge.
3. **Proteksi Internet Laptop (Cukup dilakukan saat pertama kali pakai di kabel/port tersebut):**
   - Secara bawaan Windows kadang memindahkan koneksi internet laptop ke HP saat USB Tethering menyala.
   - Agar internet laptop **100% tetap memakai Wi-Fi/LAN laptop** (tidak menyedot kuota HP), klik tombol **"Protect Internet from USB Tethering (Metric 999)"** di dashboard laptop (`http://127.0.0.1:45881`), atau klik kanan menu System Tray SoundBridge, atau jalankan [scripts/protect-usb-metric.ps1](../scripts/protect-usb-metric.ps1).
4. Buka SoundBridge di HP (atau tap Quick Settings Tile) → aplikasi otomatis mendeteksi jalur USB RNDIS pada subnet lokal (`192.168.42.x` / gateway RNDIS) dan langsung memprioritaskannya dengan codec **Raw PCM16 5 ms (0 ms delay kompresi)**!

---

## 2. Mengapa Tidak Memakai ADB atau AOA?

| Metode | Alasan Keputusan |
| :--- | :--- |
| **USB Tethering (RNDIS)** | **Dipilih:** Nol USB Debugging, nol bentrok m-banking, memakai driver standar Windows/Android (tidak merusak MTP), dan mendukung UDP penuh dengan paket 992 byte (tanpa fragmentasi). |
| **ADB Reverse** | Ditolak sebagai jalur utama karena mengharuskan USB Debugging menyala terus (sering otomatis mati di Realme UI & diblokir aplikasi perbankan). |
| **AOA (Android Open Accessory)** | Ditolak karena driver MTP Windows mengunci perangkat sehingga memaksa ganti driver WinUSB via Zadig yang merusak transfer file biasa. |

---

## 3. Troubleshooting Cepat USB RNDIS

- **Internet laptop jadi mati saat USB Tethering aktif:** Jalankan tombol *Protect Internet from USB Tethering* di dashboard laptop (set Interface Metric `999` dan hapus default gateway `0.0.0.0/0` pada adapter RNDIS).
- **HP tidak langsung menemukan laptop lewat USB:** Pastikan **Windows Firewall** mengizinkan `soundbridge-desktop.exe` menerima UDP port `45880` pada jaringan *Private/Public* (Windows akan memunculkan pop-up izin Firewall saat pertama kali dijalankan — centang keduanya dan klik *Allow*).
