package com.soundbridge.relay

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.bluetooth.BluetoothHeadset
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkRequest
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationCompat
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Foreground Media Playback Service optimized for Android 10 (Realme 5i / Realme UI 1.0).
 *
 * Key responsibilities:
 * - Holds `WIFI_MODE_FULL_LOW_LATENCY` (API 29+) to disable Wi-Fi 802.11 power-save jitter spikes
 * - Holds `PARTIAL_WAKE_LOCK` so Snapdragon 665 keeps streaming cleanly with the screen turned off
 * - Mitigates the Android 10 AAudio headset disconnect bug via `ACTION_HEADSET_PLUG` / `BECOMING_NOISY`
 * - Listens reactively (`ConnectivityManager.NetworkCallback`, zero polling) for USB RNDIS <-> Wi-Fi handover
 * - Exits cleanly to 0% RAM & 0% battery when stopped
 */
class AudioRelayService : Service() {

    private lateinit var prefs: PrefsStore
    private val worker = Executors.newSingleThreadExecutor()

    private var wifiLowLatencyLock: WifiManager.WifiLock? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var audioManager: AudioManager? = null
    private var audioFocusRequest: AudioFocusRequest? = null
    private var connectivityManager: ConnectivityManager? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null

    private var activeEndpoint: DiscoveredEndpoint? = null
    private val isMuted = AtomicBoolean(false)
    private val isStopping = AtomicBoolean(false)

    // Fixes Android 10 AAudio headset disconnect bug + listens for USB Tethering state changes (zero polling!)
    private val audioRouteReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            val action = intent?.action ?: return
            when (action) {
                Intent.ACTION_HEADSET_PLUG,
                AudioManager.ACTION_AUDIO_BECOMING_NOISY,
                BluetoothHeadset.ACTION_CONNECTION_STATE_CHANGED -> {
                    Log.i(TAG, "Audio route event ($action) -> restarting AAudio cleanly")
                    NativeEngine.nativeRestartAudio()
                }
                ACTION_TETHER_STATE_CHANGED -> {
                    Log.i(TAG, "USB Tethering state changed -> evaluating seamless USB/Wi-Fi handover")
                    scheduleHybridReevaluate()
                }
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        prefs = PrefsStore(this)
        audioManager = getSystemService(Context.AUDIO_SERVICE) as AudioManager
        connectivityManager = getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        ensureNotificationChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopRelayAndSelf()
                return START_NOT_STICKY
            }
            ACTION_TOGGLE_MUTE -> {
                val nowMuted = !isMuted.get()
                isMuted.set(nowMuted)
                NativeEngine.nativeSetMuted(nowMuted)
                updateNotification(buildStatusLine())
                return START_STICKY
            }
            ACTION_START, null -> {
                isStopping.set(false)
                isRunning = true
                startInForeground("Mencari laptop (USB RNDIS / Wi-Fi)...")
                acquireSystemLocks()
                registerRouteAndNetworkCallbacks()
                connectBestTransport()
            }
        }
        return START_STICKY
    }

    private fun startInForeground(subtitle: String) {
        val notif = buildNotification(subtitle)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
        } else {
            startForeground(NOTIF_ID, notif)
        }
    }

    private fun connectBestTransport() {
        worker.execute {
            if (isStopping.get()) return@execute
            if (!prefs.isPaired()) {
                lastStatusMessage = "Belum di-pair dengan laptop"
                stopRelayAndSelf()
                return@execute
            }

            lastStatusMessage = "Mencari laptop..."
            val endpoint = ZeroPollDiscovery.findBestEndpoint(this, prefs)
            if (isStopping.get()) return@execute

            if (endpoint == null) {
                lastStatusMessage = "Laptop tidak ditemukan di USB maupun Wi-Fi"
                updateNotification(lastStatusMessage)
                stopRelayAndSelf()
                return@execute
            }

            switchToEndpoint(endpoint)
        }
    }

    private fun switchToEndpoint(endpoint: DiscoveredEndpoint) {
        val current = activeEndpoint
        if (current != null && current.host == endpoint.host && current.isUsb == endpoint.isUsb) {
            return
        }
        activeEndpoint = endpoint
        val seed = prefs.getOrCreateClientSeed()
        val serverPk = prefs.serverPublicKeyHex ?: return

        NativeEngine.nativeStartStream(
            host = endpoint.host,
            port = endpoint.port,
            clientSeedHex = seed,
            serverPkHex = serverPk,
            isUsb = endpoint.isUsb,
            preferPcmOnUsb = prefs.preferPcmOnUsb,
            minBufferMs = prefs.minBufferMs,
            softLimiter = prefs.softLimiterEnabled
        )
        NativeEngine.nativeSetVolume(prefs.volumeGain)
        NativeEngine.nativeSetMuted(isMuted.get())

        val modeLabel = if (endpoint.isUsb) "USB RNDIS · PCM16" else "Wi-Fi LAN · Opus"
        lastStatusMessage = "Tersambung: ${endpoint.serverName} ($modeLabel)"
        updateNotification(buildStatusLine())
        RelayTileService.requestTileSync(this)
    }

    private fun buildStatusLine(): String {
        val ep = activeEndpoint ?: return lastStatusMessage
        val mode = if (ep.isUsb) "USB RNDIS" else "Wi-Fi LAN"
        val muteTag = if (isMuted.get()) " [MUTED]" else ""
        return "${ep.serverName} · $mode$muteTag"
    }

    private fun acquireSystemLocks() {
        // 1. Android 10 (API 29) Low-Latency Wi-Fi Lock disables 802.11 power-save jitter spikes!
        val wifiMgr = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
        if (wifiMgr != null && wifiLowLatencyLock == null) {
            val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                WifiManager.WIFI_MODE_FULL_LOW_LATENCY
            } else {
                @Suppress("DEPRECATION")
                WifiManager.WIFI_MODE_FULL_HIGH_PERF
            }
            wifiLowLatencyLock = wifiMgr.createWifiLock(mode, "SoundBridge:LowLatencyWifi").apply {
                setReferenceCounted(false)
                runCatching { acquire() }
            }
        }

        // 2. Partial WakeLock keeps Snapdragon 665 awake when screen turns off
        val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager
        if (pm != null && wakeLock == null) {
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "SoundBridge:AudioStream").apply {
                setReferenceCounted(false)
                runCatching { acquire() }
            }
        }

        // 3. Request media audio focus cleanly
        val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build()
            )
            .setOnAudioFocusChangeListener { focus ->
                when (focus) {
                    AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK ->
                        NativeEngine.nativeSetVolume(prefs.volumeGain * 0.25f)
                    AudioManager.AUDIOFOCUS_GAIN ->
                        NativeEngine.nativeSetVolume(prefs.volumeGain)
                    AudioManager.AUDIOFOCUS_LOSS_TRANSIENT ->
                        NativeEngine.nativeSetMuted(true)
                }
            }
            .build()
        audioFocusRequest = req
        audioManager?.requestAudioFocus(req)
    }

    private fun registerRouteAndNetworkCallbacks() {
        val filter = IntentFilter().apply {
            addAction(Intent.ACTION_HEADSET_PLUG)
            addAction(AudioManager.ACTION_AUDIO_BECOMING_NOISY)
            addAction(BluetoothHeadset.ACTION_CONNECTION_STATE_CHANGED)
            addAction(ACTION_TETHER_STATE_CHANGED)
        }
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(audioRouteReceiver, filter, RECEIVER_NOT_EXPORTED)
            } else {
                registerReceiver(audioRouteReceiver, filter)
            }
        }

        // Zero-polling reactive network callback: detects USB RNDIS plug/unplug and switches seamlessly!
        if (networkCallback == null) {
            val cb = object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    scheduleHybridReevaluate()
                }

                override fun onLost(network: Network) {
                    scheduleHybridReevaluate()
                }
            }
            networkCallback = cb
            runCatching {
                connectivityManager?.registerNetworkCallback(NetworkRequest.Builder().build(), cb)
            }
        }
    }

    private fun scheduleHybridReevaluate() {
        worker.execute {
            if (isStopping.get()) return@execute
            // Give Android RNDIS interface ~400ms to finish DHCP before probing
            Thread.sleep(400)
            if (isStopping.get()) return@execute

            val usbEp = ZeroPollDiscovery.probeUsbOnly(prefs)
            if (usbEp != null) {
                Log.i(TAG, "USB RNDIS detected -> seamless handover to USB (${usbEp.host})")
                switchToEndpoint(usbEp)
                return@execute
            }

            // If we were on USB and cable was unplugged, seamlessly fall back to Wi-Fi LAN
            if (activeEndpoint?.isUsb == true) {
                Log.i(TAG, "USB RNDIS lost -> seamless fallback to Wi-Fi LAN")
                activeEndpoint = null
                val wifiEp = ZeroPollDiscovery.findBestEndpoint(this, prefs)
                if (wifiEp != null && !isStopping.get()) {
                    switchToEndpoint(wifiEp)
                }
            }
        }
    }

    private fun stopRelayAndSelf() {
        if (!isStopping.compareAndSet(false, true)) return
        isRunning = false
        activeEndpoint = null

        NativeEngine.nativeStopStream()
        runCatching { unregisterReceiver(audioRouteReceiver) }
        networkCallback?.let { cb ->
            runCatching { connectivityManager?.unregisterNetworkCallback(cb) }
            networkCallback = null
        }
        audioFocusRequest?.let { req ->
            runCatching { audioManager?.abandonAudioFocusRequest(req) }
            audioFocusRequest = null
        }
        runCatching { if (wifiLowLatencyLock?.isHeld == true) wifiLowLatencyLock?.release() }
        wifiLowLatencyLock = null
        runCatching { if (wakeLock?.isHeld == true) wakeLock?.release() }
        wakeLock = null

        RelayTileService.requestTileSync(this)
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        stopRelayAndSelf()
        worker.shutdownNow()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun ensureNotificationChannel() {
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val channel = NotificationChannel(
            CHANNEL_ID,
            "SoundBridge Audio Stream",
            NotificationManager.IMPORTANCE_LOW
        ).apply {
            description = "Menjaga aliran audio berlatensi rendah dari laptop saat layar mati"
            setSound(null, null)
            enableVibration(false)
        }
        nm.createNotificationChannel(channel)
    }

    private fun buildNotification(subtitle: String): Notification {
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )
        val muteIntent = PendingIntent.getService(
            this,
            1,
            Intent(this, AudioRelayService::class.java).setAction(ACTION_TOGGLE_MUTE),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )
        val stopIntent = PendingIntent.getService(
            this,
            2,
            Intent(this, AudioRelayService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )

        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_soundbridge_tile)
            .setContentTitle("SoundBridge Aktif")
            .setContentText(subtitle)
            .setOngoing(true)
            .setContentIntent(openIntent)
            .addAction(0, if (isMuted.get()) "Unmute" else "Mute", muteIntent)
            .addAction(0, "Stop", stopIntent)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .build()
    }

    private fun updateNotification(subtitle: String) {
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        nm.notify(NOTIF_ID, buildNotification(subtitle))
    }

    companion object {
        private const val TAG = "AudioRelayService"
        private const val ACTION_TETHER_STATE_CHANGED = "android.net.conn.TETHER_STATE_CHANGED"
        private const val CHANNEL_ID = "soundbridge_playback"
        private const val NOTIF_ID = 45880

        const val ACTION_START = "com.soundbridge.relay.ACTION_START"
        const val ACTION_STOP = "com.soundbridge.relay.ACTION_STOP"
        const val ACTION_TOGGLE_MUTE = "com.soundbridge.relay.ACTION_TOGGLE_MUTE"

        @Volatile
        var isRunning: Boolean = false
            private set

        @Volatile
        var lastStatusMessage: String = "Siap — Belum Tersambung"
            private set

        fun start(context: Context) {
            val intent = Intent(context, AudioRelayService::class.java).setAction(ACTION_START)
            context.startForegroundService(intent)
        }

        fun stop(context: Context) {
            val intent = Intent(context, AudioRelayService::class.java).setAction(ACTION_STOP)
            context.startService(intent)
        }

        fun toggleMute(context: Context) {
            val intent = Intent(context, AudioRelayService::class.java).setAction(ACTION_TOGGLE_MUTE)
            context.startService(intent)
        }
    }
}
