package com.soundbridge.relay

import org.json.JSONObject

data class ProbeResponse(
    val host: String,
    val port: Int,
    val serverName: String,
    val serverDeviceIdHex: String,
    val serverPublicKeyHex: String,
    val isUsb: Boolean,
    val isPaired: Boolean,
    val rttMs: Float
)

data class PairResponse(
    val ok: Boolean,
    val error: String,
    val serverName: String,
    val serverDeviceIdHex: String,
    val serverPublicKeyHex: String
)

data class StreamStats(
    val state: String = "Idle",
    val serverAddr: String = "",
    val transport: String = "-",
    val codec: String = "-",
    val sampleRate: Int = 48000,
    val rttMs: Float = 0f,
    val bufferMs: Int = 0,
    val targetBufferMs: Int = 0,
    val jitterMs: Float = 0f,
    val packetsReceived: Long = 0,
    val packetsLost: Long = 0,
    val underruns: Long = 0,
    val driftRatio: Float = 1.0f,
    val dtxSilent: Boolean = false,
    val lastError: String = ""
)

/**
 * Thin JNI interface into `libsoundbridge_core.so` (100% Rust zero-GC networking,
 * ChaCha20-Poly1305 decryption, adaptive jitter buffer, Pure-Rust Opus NEON, and AAudio output).
 */
object NativeEngine {
    init {
        System.loadLibrary("soundbridge_core")
    }

    external fun nativeGenerateSeed(): String
    external fun nativeDeriveDeviceId(seedHex: String): String
    external fun nativeProbeServer(host: String, port: Int, clientSeedHex: String, timeoutMs: Int): String
    external fun nativePairServer(
        host: String,
        port: Int,
        pin: String,
        expectedServerPk: String,
        clientSeedHex: String,
        clientName: String
    ): String

    external fun nativeStartStream(
        host: String,
        port: Int,
        clientSeedHex: String,
        serverPkHex: String,
        isUsb: Boolean,
        preferPcmOnUsb: Boolean,
        minBufferMs: Float,
        softLimiter: Boolean
    )

    external fun nativeStopStream()
    external fun nativeRestartAudio()
    external fun nativeSetVolume(gain: Float)
    external fun nativeSetMuted(muted: Boolean)
    external fun nativeSetMinBufferMs(ms: Float)
    external fun nativeGetStatsJson(): String

    fun probe(host: String, port: Int, seedHex: String, timeoutMs: Int = 400): ProbeResponse? {
        val raw = nativeProbeServer(host, port, seedHex, timeoutMs)
        if (raw.isBlank() || raw == "null") return null
        return runCatching {
            val j = JSONObject(raw)
            ProbeResponse(
                host = j.optString("host", host),
                port = j.optInt("port", port),
                serverName = j.optString("server_name", "Laptop"),
                serverDeviceIdHex = j.optString("server_device_id_hex", ""),
                serverPublicKeyHex = j.optString("server_public_key_hex", ""),
                isUsb = j.optBoolean("is_usb", false),
                isPaired = j.optBoolean("is_paired", false),
                rttMs = j.optDouble("rtt_ms", 0.0).toFloat()
            )
        }.getOrNull()
    }

    fun pair(
        host: String,
        port: Int,
        pin: String,
        expectedServerPk: String,
        seedHex: String,
        clientName: String
    ): PairResponse {
        val raw = nativePairServer(host, port, pin, expectedServerPk, seedHex, clientName)
        return runCatching {
            val j = JSONObject(raw)
            PairResponse(
                ok = j.optBoolean("ok", false),
                error = j.optString("error", ""),
                serverName = j.optString("server_name", "Laptop"),
                serverDeviceIdHex = j.optString("server_device_id_hex", ""),
                serverPublicKeyHex = j.optString("server_public_key_hex", "")
            )
        }.getOrElse {
            PairResponse(false, "JSON parse error: ${it.message}", "", "", "")
        }
    }

    fun getStats(): StreamStats {
        val raw = nativeGetStatsJson()
        return runCatching {
            val j = JSONObject(raw)
            StreamStats(
                state = j.optString("state", "Idle"),
                serverAddr = j.optString("server_addr", ""),
                transport = j.optString("transport", "-"),
                codec = j.optString("codec", "-"),
                sampleRate = j.optInt("sample_rate", 48000),
                rttMs = j.optDouble("rtt_ms", 0.0).toFloat(),
                bufferMs = j.optInt("buffer_ms", 0),
                targetBufferMs = j.optInt("target_buffer_ms", 0),
                jitterMs = j.optDouble("jitter_ms", 0.0).toFloat(),
                packetsReceived = j.optLong("packets_received", 0),
                packetsLost = j.optLong("packets_lost", 0),
                underruns = j.optLong("underruns", 0),
                driftRatio = j.optDouble("drift_ratio", 1.0).toFloat(),
                dtxSilent = j.optBoolean("dtx_silent", false),
                lastError = j.optString("last_error", "")
            )
        }.getOrDefault(StreamStats())
    }
}
