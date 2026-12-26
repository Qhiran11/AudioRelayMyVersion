package com.soundbridge.relay

import android.content.Context
import android.content.SharedPreferences

/**
 * Lightweight private persistent storage for Ed25519 client identity, paired server public key,
 * last-known fast-path IP address, and user audio preferences.
 */
class PrefsStore(context: Context) {
    private val prefs: SharedPreferences =
        context.applicationContext.getSharedPreferences("soundbridge_prefs", Context.MODE_PRIVATE)

    fun getOrCreateClientSeed(): String {
        val existing = prefs.getString(KEY_CLIENT_SEED, null)
        if (!existing.isNullOrBlank() && existing.length == 64) {
            return existing
        }
        val fresh = NativeEngine.nativeGenerateSeed()
        prefs.edit().putString(KEY_CLIENT_SEED, fresh).apply()
        return fresh
    }

    fun isPaired(): Boolean = !serverPublicKeyHex.isNullOrBlank()

    var serverName: String
        get() = prefs.getString(KEY_SERVER_NAME, "") ?: ""
        set(value) = prefs.edit().putString(KEY_SERVER_NAME, value).apply()

    var serverDeviceIdHex: String
        get() = prefs.getString(KEY_SERVER_ID, "") ?: ""
        set(value) = prefs.edit().putString(KEY_SERVER_ID, value).apply()

    var serverPublicKeyHex: String?
        get() = prefs.getString(KEY_SERVER_PK, null)
        set(value) = prefs.edit().putString(KEY_SERVER_PK, value).apply()

    var lastHost: String
        get() = prefs.getString(KEY_LAST_HOST, "") ?: ""
        set(value) = prefs.edit().putString(KEY_LAST_HOST, value).apply()

    var lastPort: Int
        get() = prefs.getInt(KEY_LAST_PORT, 45880)
        set(value) = prefs.edit().putInt(KEY_LAST_PORT, value).apply()

    var preferPcmOnUsb: Boolean
        get() = prefs.getBoolean(KEY_PREFER_PCM_USB, true)
        set(value) = prefs.edit().putBoolean(KEY_PREFER_PCM_USB, value).apply()

    var softLimiterEnabled: Boolean
        get() = prefs.getBoolean(KEY_SOFT_LIMITER, true)
        set(value) = prefs.edit().putBoolean(KEY_SOFT_LIMITER, value).apply()

    var minBufferMs: Float
        get() = prefs.getFloat(KEY_MIN_BUFFER_MS, 20f)
        set(value) = prefs.edit().putFloat(KEY_MIN_BUFFER_MS, value).apply()

    var volumeGain: Float
        get() = prefs.getFloat(KEY_VOLUME_GAIN, 1.0f)
        set(value) = prefs.edit().putFloat(KEY_VOLUME_GAIN, value).apply()

    fun savePairedServer(name: String, deviceId: String, pubKeyHex: String, host: String, port: Int) {
        prefs.edit()
            .putString(KEY_SERVER_NAME, name)
            .putString(KEY_SERVER_ID, deviceId)
            .putString(KEY_SERVER_PK, pubKeyHex)
            .putString(KEY_LAST_HOST, host)
            .putInt(KEY_LAST_PORT, port)
            .apply()
    }

    companion object {
        private const val KEY_CLIENT_SEED = "client_ed25519_seed"
        private const val KEY_SERVER_NAME = "server_name"
        private const val KEY_SERVER_ID = "server_device_id"
        private const val KEY_SERVER_PK = "server_ed25519_pk"
        private const val KEY_LAST_HOST = "last_host"
        private const val KEY_LAST_PORT = "last_port"
        private const val KEY_PREFER_PCM_USB = "prefer_pcm_usb"
        private const val KEY_SOFT_LIMITER = "soft_limiter"
        private const val KEY_MIN_BUFFER_MS = "min_buffer_ms"
        private const val KEY_VOLUME_GAIN = "volume_gain"
    }
}
