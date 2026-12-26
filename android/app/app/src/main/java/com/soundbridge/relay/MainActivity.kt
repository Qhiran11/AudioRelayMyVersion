package com.soundbridge.relay

import android.Manifest
import android.annotation.SuppressLint
import android.app.AlertDialog
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.provider.Settings
import android.text.InputType
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.SeekBar
import android.widget.Switch
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import java.util.concurrent.Executors

/**
 * Ultra-light Classic XML Views Main Activity (< 20 MB RAM, instant cold start on Realme 5i).
 *
 * Also handles `soundbridge://pair?...` deep links scanned directly by the phone's built-in camera app.
 */
class MainActivity : AppCompatActivity() {

    private lateinit var prefs: PrefsStore
    private val uiHandler = Handler(Looper.getMainLooper())
    private val ioExecutor = Executors.newSingleThreadExecutor()

    private lateinit var tvTransportBadge: TextView
    private lateinit var tvServerTitle: TextView
    private lateinit var tvStatusSub: TextView
    private lateinit var tvTelemetry: TextView
    private lateinit var tvVolumeLabel: TextView
    private lateinit var tvBufferLabel: TextView
    private lateinit var tvBatteryStatus: TextView
    private lateinit var btnConnectToggle: Button
    private lateinit var btnMute: Button
    private lateinit var btnPair: Button
    private lateinit var btnUsbTether: Button
    private lateinit var btnBatteryOpt: Button
    private lateinit var btnAppInfo: Button
    private lateinit var seekVolume: SeekBar
    private lateinit var seekBuffer: SeekBar
    private lateinit var swUsbPcm: Switch
    private lateinit var swLimiter: Switch

    private val pollRunnable = object : Runnable {
        override fun run() {
            refreshUi()
            uiHandler.postDelayed(this, 450)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)

        prefs = PrefsStore(this)
        // Ensure client Ed25519 identity exists immediately
        prefs.getOrCreateClientSeed()

        bindViews()
        setupListeners()
        requestPostNotificationsIfNeeded()
        handleDeepLinkIntent(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleDeepLinkIntent(intent)
    }

    override fun onResume() {
        super.onResume()
        refreshBatteryStatus()
        refreshUi()
        uiHandler.post(pollRunnable)
    }

    override fun onPause() {
        uiHandler.removeCallbacks(pollRunnable)
        super.onPause()
    }

    override fun onDestroy() {
        ioExecutor.shutdownNow()
        super.onDestroy()
    }

    private fun bindViews() {
        tvTransportBadge = findViewById(R.id.tvTransportBadge)
        tvServerTitle = findViewById(R.id.tvServerTitle)
        tvStatusSub = findViewById(R.id.tvStatusSub)
        tvTelemetry = findViewById(R.id.tvTelemetry)
        tvVolumeLabel = findViewById(R.id.tvVolumeLabel)
        tvBufferLabel = findViewById(R.id.tvBufferLabel)
        tvBatteryStatus = findViewById(R.id.tvBatteryStatus)
        btnConnectToggle = findViewById(R.id.btnConnectToggle)
        btnMute = findViewById(R.id.btnMute)
        btnPair = findViewById(R.id.btnPair)
        btnUsbTether = findViewById(R.id.btnUsbTether)
        btnBatteryOpt = findViewById(R.id.btnBatteryOpt)
        btnAppInfo = findViewById(R.id.btnAppInfo)
        seekVolume = findViewById(R.id.seekVolume)
        seekBuffer = findViewById(R.id.seekBuffer)
        swUsbPcm = findViewById(R.id.swUsbPcm)
        swLimiter = findViewById(R.id.swLimiter)

        val volPct = (prefs.volumeGain * 100f).toInt().coerceIn(0, 150)
        seekVolume.progress = volPct
        tvVolumeLabel.text = "Volume Gain: $volPct%"

        val bufMs = prefs.minBufferMs.toInt().coerceIn(5, 80)
        seekBuffer.progress = (bufMs - 5).coerceIn(0, 75)
        tvBufferLabel.text = "Target Buffer Minimum: $bufMs ms"

        swUsbPcm.isChecked = prefs.preferPcmOnUsb
        swLimiter.isChecked = prefs.softLimiterEnabled
    }

    private fun setupListeners() {
        btnConnectToggle.setOnClickListener {
            if (AudioRelayService.isRunning) {
                AudioRelayService.stop(this)
            } else {
                if (!prefs.isPaired()) {
                    showPairDialog()
                } else {
                    AudioRelayService.start(this)
                }
            }
            uiHandler.postDelayed({ refreshUi() }, 150)
        }

        btnMute.setOnClickListener {
            if (AudioRelayService.isRunning) {
                AudioRelayService.toggleMute(this)
            }
        }

        btnPair.setOnClickListener { showPairDialog() }

        btnUsbTether.setOnClickListener { openUsbTetheringSettings() }

        btnBatteryOpt.setOnClickListener { requestBatteryOptimizationExemption() }

        btnAppInfo.setOnClickListener {
            val intent = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).apply {
                data = Uri.fromParts("package", packageName, null)
            }
            runCatching { startActivity(intent) }
        }

        seekVolume.setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
            override fun onProgressChanged(sb: SeekBar?, progress: Int, fromUser: Boolean) {
                tvVolumeLabel.text = "Volume Gain: $progress%"
                val gain = progress / 100f
                prefs.volumeGain = gain
                NativeEngine.nativeSetVolume(gain)
            }

            override fun onStartTrackingTouch(sb: SeekBar?) {}
            override fun onStopTrackingTouch(sb: SeekBar?) {}
        })

        seekBuffer.setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
            override fun onProgressChanged(sb: SeekBar?, progress: Int, fromUser: Boolean) {
                val ms = progress + 5
                tvBufferLabel.text = "Target Buffer Minimum: $ms ms"
                prefs.minBufferMs = ms.toFloat()
                NativeEngine.nativeSetMinBufferMs(ms.toFloat())
            }

            override fun onStartTrackingTouch(sb: SeekBar?) {}
            override fun onStopTrackingTouch(sb: SeekBar?) {}
        })

        swUsbPcm.setOnCheckedChangeListener { _, checked ->
            prefs.preferPcmOnUsb = checked
        }

        swLimiter.setOnCheckedChangeListener { _, checked ->
            prefs.softLimiterEnabled = checked
        }
    }

    private fun refreshUi() {
        val paired = prefs.isPaired()
        tvServerTitle.text = if (paired) {
            "Laptop Terpercaya: ${prefs.serverName.ifBlank { prefs.lastHost }}"
        } else {
            "Belum ada laptop yang di-pair"
        }

        val running = AudioRelayService.isRunning
        btnConnectToggle.text = if (running) getString(R.string.btn_disconnect) else getString(R.string.btn_connect)
        btnMute.isEnabled = running

        val stats = NativeEngine.getStats()
        if (running) {
            val badgeText = when {
                stats.transport.contains("USB", ignoreCase = true) -> "USB RNDIS"
                stats.transport.contains("Wi-Fi", ignoreCase = true) -> "WI-FI LAN"
                else -> stats.state.uppercase()
            }
            tvTransportBadge.text = badgeText
            tvTransportBadge.setTextColor(
                ContextCompat.getColor(
                    this,
                    if (stats.state == "Connected") R.color.accent_green else R.color.accent_amber
                )
            )
            tvStatusSub.text = if (stats.lastError.isNotBlank()) {
                "⚠ ${stats.lastError}"
            } else if (stats.dtxSilent) {
                "Tersambung · DTX Hemat Daya (Laptop Hening)"
            } else {
                AudioRelayService.lastStatusMessage
            }
        } else {
            tvTransportBadge.text = "IDLE"
            tvTransportBadge.setTextColor(ContextCompat.getColor(this, R.color.text_muted))
            tvStatusSub.text = if (paired) {
                "Standby (0% baterai) · IP terakhir: ${prefs.lastHost.ifBlank { "-" }}"
            } else {
                getString(R.string.status_idle)
            }
        }

        tvTelemetry.text = String.format(
            "State    : %s (%s)\nCodec    : %s\nRTT      : %.1f ms\nBuffer   : %d ms (target %d ms)\nJitter   : %.1f ms\nPackets  : %d rx / %d lost\nDrift    : %.4fx",
            stats.state,
            stats.serverAddr.ifBlank { "-" },
            stats.codec,
            stats.rttMs,
            stats.bufferMs,
            stats.targetBufferMs,
            stats.jitterMs,
            stats.packetsReceived,
            stats.packetsLost,
            stats.driftRatio
        )
    }

    private fun refreshBatteryStatus() {
        val pm = getSystemService(POWER_SERVICE) as PowerManager
        val ignoring = pm.isIgnoringBatteryOptimizations(packageName)
        tvBatteryStatus.text = if (ignoring) {
            "✅ Optimasi baterai sudah dimatikan. Pastikan 'Izinkan Aktivitas Latar Belakang' & matikan 'App Freeze' di Info Aplikasi Realme UI."
        } else {
            "⚠ Optimasi baterai masih aktif! Ketuk 'Whitelist Baterai Realme UI' agar audio tidak putus saat layar HP dimatikan."
        }
    }

    /**
     * Handle `soundbridge://pair?host=...&port=...&pk=...&pin=...&name=...`
     * scanned via Realme 5i's built-in Camera QR scanner.
     */
    private fun handleDeepLinkIntent(intent: Intent?) {
        val uri = intent?.data ?: return
        if (uri.scheme != "soundbridge" || uri.host != "pair") return
        val host = uri.getQueryParameter("host") ?: return
        val port = uri.getQueryParameter("port")?.toIntOrNull() ?: 45880
        val pk = uri.getQueryParameter("pk") ?: ""
        val pin = uri.getQueryParameter("pin") ?: return
        executePairing(host, port, pin, pk)
    }

    private fun showPairDialog() {
        val container = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(48, 28, 48, 8)
        }
        val etHost = EditText(this).apply {
            hint = "IP Laptop (contoh: 192.168.1.10)"
            setText(prefs.lastHost)
        }
        val etPin = EditText(this).apply {
            hint = "PIN 6 Digit dari Dashboard Laptop"
            inputType = InputType.TYPE_CLASS_NUMBER
        }
        container.addView(etHost)
        container.addView(etPin)

        AlertDialog.Builder(this)
            .setTitle("One-Time Pairing (TOFU)")
            .setMessage("Buka dashboard laptop (http://127.0.0.1:45881) lalu klik 'Open Pairing QR / PIN'. Kamu juga bisa langsung scan QR lewat kamera HP.")
            .setView(container)
            .setPositiveButton("Pair Sekarang") { _, _ ->
                val host = etHost.text.toString().trim()
                val pin = etPin.text.toString().trim()
                if (host.isEmpty() || pin.length != 6) {
                    Toast.makeText(this, "Masukkan IP laptop & PIN 6 digit yang valid", Toast.LENGTH_LONG).show()
                } else {
                    executePairing(host, 45880, pin, "")
                }
            }
            .setNegativeButton("Batal", null)
            .show()
    }

    private fun executePairing(host: String, port: Int, pin: String, expectedPk: String) {
        Toast.makeText(this, "Menghubungi laptop $host...", Toast.LENGTH_SHORT).show()
        val seed = prefs.getOrCreateClientSeed()
        val deviceName = "${Build.MANUFACTURER} ${Build.MODEL}".trim()

        ioExecutor.execute {
            val res = NativeEngine.pair(host, port, pin, expectedPk, seed, deviceName)
            uiHandler.post {
                if (res.ok) {
                    prefs.savePairedServer(
                        name = res.serverName,
                        deviceId = res.serverDeviceIdHex,
                        pubKeyHex = res.serverPublicKeyHex,
                        host = host,
                        port = port
                    )
                    Toast.makeText(
                        this,
                        "✅ Berhasil pair dengan ${res.serverName}!",
                        Toast.LENGTH_LONG
                    ).show()
                    RelayTileService.requestTileSync(this)
                    refreshUi()
                } else {
                    Toast.makeText(this, "❌ Pairing gagal: ${res.error}", Toast.LENGTH_LONG).show()
                }
            }
        }
    }

    private fun openUsbTetheringSettings() {
        // Direct jump to Android Tethering settings (1-tap USB Tethering, zero USB Debugging needed!)
        val tetherIntent = Intent().apply {
            setClassName("com.android.settings", "com.android.settings.TetherSettings")
        }
        runCatching { startActivity(tetherIntent) }
            .onFailure {
                runCatching { startActivity(Intent(Settings.ACTION_WIRELESS_SETTINGS)) }
            }
    }

    @SuppressLint("BatteryLife")
    private fun requestBatteryOptimizationExemption() {
        val intent = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS).apply {
            data = Uri.parse("package:$packageName")
        }
        runCatching { startActivity(intent) }
            .onFailure {
                runCatching { startActivity(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)) }
            }
    }

    private fun requestPostNotificationsIfNeeded() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS)
                != PackageManager.PERMISSION_GRANTED
            ) {
                ActivityCompat.requestPermissions(
                    this,
                    arrayOf(Manifest.permission.POST_NOTIFICATIONS),
                    1001
                )
            }
        }
    }
}
