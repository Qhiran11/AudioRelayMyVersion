package com.soundbridge.relay

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.util.Log
import java.io.File
import java.net.Inet4Address
import java.net.NetworkInterface
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

data class DiscoveredEndpoint(
    val host: String,
    val port: Int,
    val isUsb: Boolean,
    val serverName: String
)

/**
 * Zero-Polling 3-Stage Endpoint Lookup:
 *
 * 1. **Stage 1 — USB RNDIS Instant Probe (< 5 ms):** Checks active `rndis0`/`usb0` tethering
 *    ARP peers so USB Tethering connects instantly with highest priority.
 * 2. **Stage 2 — Last-Known Wi-Fi Unicast Probe (< 5 ms):** Sends a single UDP Probe directly to
 *    the laptop's last IP without waking mDNS if DHCP stayed unchanged.
 * 3. **Stage 3 — Bounded mDNS Fallback (max 8 seconds):** Uses Android `NsdManager` ONLY when
 *    both fast paths miss, and stops discovery the millisecond the trusted server resolves.
 *
 * Never runs background polling loops when the service is idle.
 */
object ZeroPollDiscovery {
    private const val TAG = "ZeroPollDiscovery"
    private const val SERVICE_TYPE = "_soundbridge._udp."

    /**
     * Find the highest-priority reachable endpoint for the paired laptop (USB RNDIS > Wi-Fi LAN).
     * Must be called on a background thread.
     */
    fun findBestEndpoint(context: Context, prefs: PrefsStore): DiscoveredEndpoint? {
        val seed = prefs.getOrCreateClientSeed()
        val expectedPk = prefs.serverPublicKeyHex ?: return null
        val port = prefs.lastPort

        // Stage 1: Check USB Tethering (RNDIS) peers first — Priority 1!
        val usbCandidate = probeUsbRndisPeers(seed, expectedPk, port)
        if (usbCandidate != null) {
            Log.i(TAG, "Stage 1 HIT (USB RNDIS): ${usbCandidate.host}:${usbCandidate.port}")
            return usbCandidate
        }

        // Stage 2: Fast unicast probe to last-known Wi-Fi IP (< 5ms, zero mDNS wake)
        val lastHost = prefs.lastHost
        if (lastHost.isNotBlank()) {
            val probe = NativeEngine.probe(lastHost, port, seed, timeoutMs = 350)
            if (probe != null && probe.serverPublicKeyHex.equals(expectedPk, ignoreCase = true)) {
                Log.i(TAG, "Stage 2 HIT (Last-IP Unicast): ${probe.host}:${probe.port} (${probe.rttMs} ms)")
                return DiscoveredEndpoint(probe.host, probe.port, probe.isUsb, probe.serverName)
            }
        }

        // Stage 3: Bounded short mDNS discovery (hard cap 8 seconds, stopped immediately on match)
        val mdnsHit = shortMdnsLookup(context, seed, expectedPk, timeoutSec = 8)
        if (mdnsHit != null) {
            Log.i(TAG, "Stage 3 HIT (Short mDNS): ${mdnsHit.host}:${mdnsHit.port} (usb=${mdnsHit.isUsb})")
            if (!mdnsHit.isUsb) {
                prefs.lastHost = mdnsHit.host
                prefs.lastPort = mdnsHit.port
            }
            return mdnsHit
        }

        return null
    }

    /**
     * Check strictly whether a USB RNDIS laptop peer is currently reachable (used for seamless Wi-Fi -> USB handover).
     */
    fun probeUsbOnly(prefs: PrefsStore): DiscoveredEndpoint? {
        val seed = prefs.getOrCreateClientSeed()
        val expectedPk = prefs.serverPublicKeyHex ?: return null
        return probeUsbRndisPeers(seed, expectedPk, prefs.lastPort)
    }

    private fun probeUsbRndisPeers(seed: String, expectedPk: String, port: Int): DiscoveredEndpoint? {
        val rndisSubnets = findLocalRndisInterfaces()
        if (rndisSubnets.isEmpty()) return null

        val candidateIps = LinkedHashSet<String>()
        // 1. Single-shot point-to-point RNDIS subnet broadcast (< 2ms, works even when Android 10 SELinux blocks /proc/net/arp!)
        rndisSubnets.forEach { prefix -> candidateIps.add("${prefix}255") }
        // 2. Secondary fallback: Linux ARP / ip neigh table entries on rndis0/usb0
        readArpPeersForPrefixes(rndisSubnets).forEach { candidateIps.add(it) }

        for (ip in candidateIps) {
            val res = NativeEngine.probe(ip, port, seed, timeoutMs = 250)
            if (res != null && res.serverPublicKeyHex.equals(expectedPk, ignoreCase = true)) {
                return DiscoveredEndpoint(res.host, res.port, isUsb = true, serverName = res.serverName)
            }
        }
        return null
    }

    private fun findLocalRndisInterfaces(): List<String> {
        val prefixes = mutableListOf<String>()
        runCatching {
            val ifaces = NetworkInterface.getNetworkInterfaces() ?: return emptyList()
            while (ifaces.hasMoreElements()) {
                val nif = ifaces.nextElement()
                if (!nif.isUp || nif.isLoopback) continue
                val name = nif.name.lowercase()
                val isUsbName = name.startsWith("rndis") || name.startsWith("usb") || name.startsWith("ncm")
                val addrs = nif.inetAddresses
                while (addrs.hasMoreElements()) {
                    val addr = addrs.nextElement()
                    if (addr is Inet4Address) {
                        val ip = addr.hostAddress ?: continue
                        val parts = ip.split(".")
                        if (parts.size == 4) {
                            val prefix = "${parts[0]}.${parts[1]}.${parts[2]}."
                            val isRndisSubnet = prefix.startsWith("192.168.42.") ||
                                prefix.startsWith("192.168.43.") ||
                                prefix.startsWith("192.168.44.") ||
                                prefix.startsWith("192.168.45.")
                            if (isUsbName || isRndisSubnet) {
                                prefixes.add(prefix)
                            }
                        }
                    }
                }
            }
        }
        return prefixes.distinct()
    }

    private fun readArpPeersForPrefixes(prefixes: List<String>): List<String> {
        val peers = mutableListOf<String>()
        runCatching {
            val arpFile = File("/proc/net/arp")
            if (arpFile.exists() && arpFile.canRead()) {
                arpFile.forEachLine { line ->
                    val cols = line.trim().split(Regex("\\s+"))
                    if (cols.size >= 4 && cols[0] != "IP") {
                        val ip = cols[0]
                        val mac = cols[3]
                        if (mac != "00:00:00:00:00:00" && prefixes.any { ip.startsWith(it) }) {
                            peers.add(ip)
                        }
                    }
                }
            }
        }
        // Fallback: check `ip neigh` if /proc/net/arp was restricted
        if (peers.isEmpty()) {
            runCatching {
                val proc = Runtime.getRuntime().exec(arrayOf("ip", "neigh"))
                proc.inputStream.bufferedReader().forEachLine { line ->
                    val token = line.trim().split(Regex("\\s+")).firstOrNull() ?: return@forEachLine
                    if (prefixes.any { token.startsWith(it) }) {
                        peers.add(token)
                    }
                }
            }
        }
        return peers.distinct()
    }

    @Suppress("DEPRECATION")
    private fun shortMdnsLookup(
        context: Context,
        seed: String,
        expectedPk: String,
        timeoutSec: Long
    ): DiscoveredEndpoint? {
        val nsd = context.applicationContext.getSystemService(Context.NSD_SERVICE) as? NsdManager
            ?: return null
        val wifi = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
        val multicastLock = wifi?.createMulticastLock("SoundBridge:ShortMdns")?.apply {
            setReferenceCounted(false)
            runCatching { acquire() }
        }

        val found = AtomicReference<DiscoveredEndpoint?>(null)
        val latch = CountDownLatch(1)

        val listener = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(serviceType: String) {}
            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                latch.countDown()
            }
            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
            override fun onDiscoveryStopped(serviceType: String) {}
            override fun onServiceLost(serviceInfo: NsdServiceInfo) {}

            override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                if (found.get() != null) return
                nsd.resolveService(serviceInfo, object : NsdManager.ResolveListener {
                    override fun onResolveFailed(info: NsdServiceInfo, errorCode: Int) {}
                    override fun onServiceResolved(info: NsdServiceInfo) {
                        val host = info.host?.hostAddress ?: return
                        val port = info.port
                        val probe = NativeEngine.probe(host, port, seed, timeoutMs = 400)
                        if (probe != null && probe.serverPublicKeyHex.equals(expectedPk, ignoreCase = true)) {
                            if (found.compareAndSet(
                                    null,
                                    DiscoveredEndpoint(probe.host, probe.port, probe.isUsb, probe.serverName)
                                )
                            ) {
                                latch.countDown()
                            }
                        }
                    }
                })
            }
        }

        return try {
            nsd.discoverServices(SERVICE_TYPE, NsdManager.PROTOCOL_DNS_SD, listener)
            latch.await(timeoutSec, TimeUnit.SECONDS)
            found.get()
        } catch (e: Exception) {
            Log.w(TAG, "mDNS lookup error: ${e.message}")
            null
        } finally {
            // Always stop mDNS immediately and release MulticastLock to guarantee 0% battery waste
            runCatching { nsd.stopServiceDiscovery(listener) }
            runCatching { if (multicastLock?.isHeld == true) multicastLock.release() }
        }
    }
}
