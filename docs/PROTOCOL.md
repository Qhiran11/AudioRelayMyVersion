# Spesifikasi Wire Protocol SoundBridge v1

Dokumen ini mendefinisikan format biner paket jaringan, skema autentikasi **TOFU (Trust On First Use)**, enkripsi **AEAD ChaCha20-Poly1305**, dan mesin status koneksi untuk SoundBridge v1 (`shared/protocol`).

Seluruh bilangan multi-byte menggunakan urutan **Little-Endian**. Port UDP default: **`45880`**. Service mDNS pasif: **`_soundbridge._udp.local.`**.

---

## 1. Header Umum (4 Byte Pertama)

| Offset | Ukuran | Field | Nilai / Keterangan |
| :---: | :---: | :--- | :--- |
| `0..2` | 2 B | `magic` | `0x53 0x42` (`"SB"`) |
| `2` | 1 B | `version` | `0x01` (Protokol v1) |
| `3` | 1 B | `packet_type` | Jenis paket (lihat tabel di bawah) |

### Daftar `packet_type`

| Kode | Nama | Arah | Fungsi |
| :---: | :--- | :---: | :--- |
| `0x01` | `PairRequest` | HP → PC | Permintaan pairing sekali pakai dengan bukti PIN |
| `0x02` | `PairResponse` | PC → HP | Jawaban pairing bertanda tangan Ed25519 |
| `0x03` | `Hello` | HP → PC | 1-RTT Silent Auth dari perangkat terpercaya |
| `0x04` | `HelloAck` | PC → HP | Persetujuan sesi + parameter codec & kunci X25519 ephemeral |
| `0x10` | `AudioFrame` | PC → HP | Paket audio terenkripsi AEAD (hot path) |
| `0x11` | `Keepalive` | Dua Arah | Ping/Pong RTT, pelaporan buffer/loss, & deteksi pindah jalur |
| `0x12` | `Disconnect` | Dua Arah | Pemutusan sesi secara bersih |
| `0x13` | `Probe` | HP → PC | Cek ketersediaan cepat (zero-polling unicast < 5 ms) |
| `0x14` | `ProbeAck` | PC → HP | Identitas server, status USB/LAN, & status pairing |

---

## 2. Alur Kriptografi & Autentikasi

### A. Identitas Permanen (Ed25519)
- Setiap perangkat menghasilkan pasangan kunci **Ed25519** sekali saat pertama kali dijalankan.
- `device_id` (16 byte) diturunkan secara deterministik: `SHA-256(ed25519_public_key)[0..16]`.
- Laptop menyimpan kunci di `%APPDATA%\SoundBridge\config.json`; HP menyimpan di `SharedPreferences` privat aplikasi (mode `MODE_PRIVATE`).

### B. One-Time Pairing (TOFU)
1. User membuka jendela pairing (5 menit) di dashboard laptop (`http://127.0.0.1:45881`). Laptop menghasilkan PIN 6 digit acak dan menampilkan QR URI:
   ```text
   soundbridge://pair?host=<IP>&port=45880&pk=<SERVER_ED25519_HEX>&pin=<6DIGIT>&name=<HOST>
   ```
2. PIN **tidak pernah dikirim plaintext** lewat jaringan. HP menghitung bukti kriptografis:
   ```text
   pin_proof = SHA-256("soundbridge-pin-v1:" || pin || client_ed25519_pk || server_ed25519_pk)
   ```
3. Laptop memverifikasi `pin_proof`, menyimpan `(client_device_id, client_ed25519_pk, client_name)` ke daftar *trusted clients*, lalu menandatangani `PairResponse` dengan kunci privat Ed25519 server.
4. HP memverifikasi tanda tangan dan menyimpan `server_ed25519_pk`. Pairing selesai seumur hidup.

### C. 1-RTT Silent Auth & Forward Secrecy (`Hello` ↔ `HelloAck`)
1. HP membuat kunci ephemeral **X25519** baru + `client_nonce` (16 byte), menandatangani payload `Hello` dengan Ed25519 HP, dan mengirim ke laptop.
2. Laptop memeriksa apakah `client_device_id` ada di daftar terpercaya dan memverifikasi tanda tangan Ed25519. Jika asing → ditolak langsung (`STATUS_UNTRUSTED`).
3. Laptop membuat kunci ephemeral **X25519** baru + `server_nonce` (16 byte) + `session_id` (u32 acak), menandatangani `HelloAck` (mengikat `client_nonce` terhadap *replay attack*), dan mengirim kembali.
4. Kedua pihak menghitung kunci sesi **ChaCha20-Poly1305** 256-bit secara identik:
   ```text
   shared_secret = X25519(local_ephemeral_priv, peer_ephemeral_pub)
   session_key   = HKDF-SHA256(ikm = shared_secret, salt = client_nonce || server_nonce, info = "soundbridge-v1-aead-key")
   ```

---

## 3. Format Paket `AudioFrame` (`0x10`) — Hot Path

```text
 0       2       3       4               8              12      13      14      16
+-------+-------+-------+---------------+---------------+-------+-------+-------+
| "SB"  |  v1   | 0x10  |  session_id   |      seq      | codec | flags | fsamp |  <- 16-byte AAD
+-------+-------+-------+---------------+---------------+-------+-------+-------+
|             ChaCha20-Poly1305 Encrypted Audio Payload (0..1280 B)             |
+-------------------------------------------------------------------------------+
|                       Poly1305 Authentication Tag (16 B)                      |
+-------------------------------------------------------------------------------+
```

- **AEAD AAD (Additional Authenticated Data):** 16 byte header `[0..16]` ikut diautentikasi sehingga perubahan `seq`, `codec`, atau `flags` langsung ditolak.
- **AEAD Nonce (12 byte):** `[session_id_le (4B) || seq_le (4B) || 0x00000000 (4B)]` → nol byte overhead nonce tambahan di jaringan!
- **`codec`:** `0` = Raw PCM16 Stereo LE (5 ms = 240 samples → 960 B payload → **992 B total**, bebas fragmentasi MTU 1500!), `1` = Opus Stereo (10 ms = 480 samples → ~120–160 B), `2` = DTX Silence Marker (0 B payload).
- **`flags`:** bit 0 (`0x01`) = USB RNDIS transport, bit 1 (`0x02`) = Opus In-Band FEC, bit 2 (`0x04`) = Stream Discontinuity.
