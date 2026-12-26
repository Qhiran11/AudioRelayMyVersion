# Panduan Khusus HP Realme 5i (Android 10 / Realme UI 1.0)

Dokumen ini berisi pengaturan sekali seumur hidup agar **SoundBridge** berjalan mulus, bebas putus-putus saat layar mati, hemat baterai 5.000 mAh, dan awet dipakai jangka panjang pada **Realme 5i (RAM 4 GB, Snapdragon 665, Android 10 / Realme UI 1.0)**.

---

## 1. Whitelist Realme UI 1.0 (Wajib 1x Setup)

Realme UI 1.0 memiliki penghemat daya latar belakang (*Athena / App Freeze*) yang sangat agresif dan secara default dapat memutus stream AAudio beberapa menit setelah layar dimatikan.

Lakukan langkah berikut **cukup sekali** (tombol pintasannya juga tersedia langsung di dalam aplikasi SoundBridge pada bagian **Kesehatan Sistem Realme UI**):

1. **Izinkan Aktivitas Latar Belakang:**
   - Buka **Pengaturan (Settings) → Manajemen Aplikasi → Daftar Aplikasi → SoundBridge → Penggunaan Baterai**.
   - Aktifkan **Izinkan aktivitas latar belakang (Allow Background Activity)**.
   - Aktifkan **Izinkan pengaktifan otomatis (Allow Auto-launch)** jika ingin memakai fitur Auto-Connect.
2. **Matikan Optimasi Baterai (Doze):**
   - Buka **Pengaturan → Baterai → Pengaturan Baterai Lainnya → Optimalkan Penggunaan Baterai → SoundBridge**.
   - Pilih **Jangan Optimalkan (Don't Optimize)**.
3. **Matikan App Freeze (Pembekuan Cepat):**
   - Buka **Pengaturan → Baterai → Pembekuan Cepat Aplikasi (App Freeze)**.
   - Pastikan **SoundBridge** dalam kondisi **NONAKTIF / MATI**.
4. **Kunci di Recent Apps (Opsional tapi Direkomendasikan):**
   - Buka daftar aplikasi terbaru (*Recent Apps*), ketuk ikon titik dua di sudut kartu **SoundBridge** → pilih **Kunci (Lock)** agar tidak ikut tersapu saat kamu menekan tombol "Tutup Semua".

---

## 2. Tips Optimalisasi Wi-Fi 2.4 GHz pada Realme 5i

Sebagian besar unit Realme 5i menggunakan Wi-Fi single-band **2.4 GHz (802.11 b/g/n)** yang lebih rentan interferensi dibanding 5 GHz:

- SoundBridge otomatis mengaktifkan **`WIFI_MODE_FULL_LOW_LATENCY`** (fitur baru Android 10) selama layar menyala dan fallback ke **`WIFI_MODE_FULL_HIGH_PERF`** saat layar mati.
- Jika Wi-Fi di ruangan sedang ramai (misal banyak perangkat/Bluetooth aktif bersamaan), geser slider **Target Buffer** di aplikasi ke **30–40 ms** atau turunkan bitrate Wi-Fi di dashboard laptop dari `128 kbps` ke `96 kbps` — suara tetap jernih namun jauh lebih kebal *stuttering*.
- Untuk menonton film atau bermain game yang butuh sinkronisasi bibir ketat (**~20–30 ms**), gunakan mode **USB RNDIS** (lihat [USB_RNDIS_GUIDE.md](./USB_RNDIS_GUIDE.md)).

---

## 3. Tips Merawat Hardware Realme 5i untuk Pemakaian Jangka Panjang

- **Layar Mati Aman:** Setelah tersambung, kamu bisa langsung mematikan layar Realme 5i — audio tetap berjalan normal di latar belakang lewat *Foreground Service*, membuat suhu HP tetap dingin dan baterai 5.000 mAh sangat irit.
- **Jaga Port Micro-USB:** Gunakan mode **Wi-Fi LAN** untuk aktivitas santai harian (musik, YouTube, rapat) agar port Micro-USB Realme 5i tidak terlalu sering dicabut-colok; gunakan kabel USB saat butuh latensi rendah atau sekalian men-charge.
- **Speaker & Jack 3.5 mm:** Fitur **Soft Limiter** aktif secara default agar lonjakan suara dari laptop tidak merusak speaker mono Realme 5i. Untuk kualitas stereo penuh tanpa membebani speaker HP, kamu juga bisa mencolokkan earphone ke jack 3.5 mm bawaan Realme 5i kapan saja — stream otomatis pulih bersih tanpa bug disconnect Android 10.
- **Quick Settings Tile:** Tambahkan ubin **SoundBridge** ke bilah notifikasi cepat (tarik layar atas 2x → ikon Pensil/Edit → seret ubin *SoundBridge* ke atas) agar bisa menyambungkan/memutus audio laptop dalam 1 tap tanpa membuka aplikasi.
