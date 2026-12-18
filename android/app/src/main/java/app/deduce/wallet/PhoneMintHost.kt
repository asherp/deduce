package app.deduce.wallet

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import java.net.Inet4Address
import java.net.NetworkInterface
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import uniffi.deduce_ffi.LocalEngine
import uniffi.deduce_ffi.PhoneMint
import uniffi.deduce_ffi.PhoneMintConfig

/** Service type nearby wallets look for. */
const val NSD_TYPE = "_deduce._tcp."

/** What the owner sets for the mint on this phone. */
data class PhoneMintSettings(
    val name: String = "Deduce on ${Build.MODEL}",
    /** Fixed, so this phone's own wallet finds its units at the same URL after a restart. */
    val port: Int = 3338,
    /** msat per million tokens. */
    val inputMsatPerMtok: Long = 80_000,
    val outputMsatPerMtok: Long = 300_000,
    val maxOutputTokens: Int = 512,
    val acceptedMints: List<String> = emptyList(),
    val maxUnverifiedSat: Long = 1_000,
)

/** A mint another phone on this network announced. */
data class NearbyMint(val name: String, val url: String)

/**
 * The on-phone model and the mint serving it live for the whole process,
 * not one screen: the wallet's splitting and the mint share one loaded
 * model, and the mint keeps serving while [PhoneMintService] holds the
 * process in the foreground.
 */
object OnPhone {
    private val lock = Mutex()
    private var engine: LocalEngine? = null
    var mint: PhoneMint? = null
        private set
    private var announced: NsdManager.RegistrationListener? = null

    suspend fun engine(path: String, nCtx: UInt): LocalEngine = lock.withLock {
        engine ?: LocalEngine.load(path, nCtx).also { engine = it }
    }

    suspend fun startMint(ctx: Context, s: PhoneMintSettings, engine: LocalEngine): PhoneMint = lock.withLock {
        mint?.let { return@withLock it }
        val cfg = PhoneMintConfig(
            dataDir = ctx.filesDir.resolve("phone-mint").absolutePath,
            name = s.name,
            port = s.port.toUShort(),
            model = "gemma3-4b",
            inputMsatPerMtok = s.inputMsatPerMtok.toULong(),
            outputMsatPerMtok = s.outputMsatPerMtok.toULong(),
            maxOutputTokens = s.maxOutputTokens.toUInt(),
            acceptedMints = s.acceptedMints,
            maxUnverifiedSat = s.maxUnverifiedSat.toULong(),
        )
        val m = PhoneMint.start(cfg, engine)
        mint = m
        ContextCompat.startForegroundService(ctx, Intent(ctx, PhoneMintService::class.java))
        announce(ctx, s.name, m.port().toInt())
        m
    }

    fun stopMint(ctx: Context) {
        announced?.let { runCatching { nsd(ctx).unregisterService(it) } }
        announced = null
        mint?.stop()
        mint?.close()
        mint = null
        ctx.stopService(Intent(ctx, PhoneMintService::class.java))
    }

    /** Free the model (and stop the mint that serves it). */
    fun close(ctx: Context) {
        stopMint(ctx)
        engine?.close()
        engine = null
    }

    private fun nsd(ctx: Context) = ctx.getSystemService(Context.NSD_SERVICE) as NsdManager

    /** Announce the mint on the local network (mDNS), so nearby wallets list it. */
    private fun announce(ctx: Context, name: String, port: Int) {
        val info = NsdServiceInfo().apply {
            serviceName = name
            serviceType = NSD_TYPE
            setPort(port)
        }
        val l = object : NsdManager.RegistrationListener {
            override fun onServiceRegistered(i: NsdServiceInfo) {}
            override fun onRegistrationFailed(i: NsdServiceInfo, code: Int) {}
            override fun onServiceUnregistered(i: NsdServiceInfo) {}
            override fun onUnregistrationFailed(i: NsdServiceInfo, code: Int) {}
        }
        runCatching { nsd(ctx).registerService(info, NsdManager.PROTOCOL_DNS_SD, l) }.onSuccess { announced = l }
    }
}

/** This phone's addresses on its networks (Wi-Fi, its own hotspot), for others to type in. */
fun lanAddresses(): List<String> = runCatching {
    NetworkInterface.getNetworkInterfaces().toList()
        .filter { it.isUp && !it.isLoopback }
        .flatMap { it.inetAddresses.toList() }
        .filterIsInstance<Inet4Address>()
        .filter { it.isSiteLocalAddress }
        .map { it.hostAddress ?: "" }
        .filter { it.isNotBlank() }
        .distinct()
}.getOrDefault(emptyList())

/**
 * Finds mints nearby phones announce. Lists each one once it resolves to
 * an address.
 */
class NearbyMints(ctx: Context, private val onChange: (List<NearbyMint>) -> Unit) {
    private val nsd = ctx.getSystemService(Context.NSD_SERVICE) as NsdManager
    private val found = linkedMapOf<String, NearbyMint>()
    private var listener: NsdManager.DiscoveryListener? = null

    fun start() {
        if (listener != null) return
        val l = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(type: String) {}
            override fun onDiscoveryStopped(type: String) {}
            override fun onStartDiscoveryFailed(type: String, code: Int) {}
            override fun onStopDiscoveryFailed(type: String, code: Int) {}
            override fun onServiceFound(info: NsdServiceInfo) = resolve(info)
            override fun onServiceLost(info: NsdServiceInfo) {
                synchronized(found) { found.remove(info.serviceName) }
                publish()
            }
        }
        listener = l
        runCatching { nsd.discoverServices(NSD_TYPE, NsdManager.PROTOCOL_DNS_SD, l) }
    }

    fun stop() {
        listener?.let { runCatching { nsd.stopServiceDiscovery(it) } }
        listener = null
    }

    @Suppress("DEPRECATION")
    private fun resolve(info: NsdServiceInfo) {
        nsd.resolveService(info, object : NsdManager.ResolveListener {
            override fun onResolveFailed(i: NsdServiceInfo, code: Int) {}
            override fun onServiceResolved(i: NsdServiceInfo) {
                val host = i.host?.hostAddress ?: return
                // Our own mint shows up too; the wallet reaches it on loopback instead.
                if (host in lanAddresses()) return
                synchronized(found) { found[i.serviceName] = NearbyMint(i.serviceName, "http://$host:${i.port}") }
                publish()
            }
        })
    }

    private fun publish() = onChange(synchronized(found) { found.values.toList() })
}

/**
 * Keeps the process (and the mint in it) running while the phone serves
 * others, with a notification saying so. Holds the CPU and Wi-Fi awake.
 */
class PhoneMintService : Service() {
    private var wake: PowerManager.WakeLock? = null
    private var wifi: WifiManager.WifiLock? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(NotificationChannel(CHANNEL, "Mint on this phone", NotificationManager.IMPORTANCE_LOW))
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        val port = OnPhone.mint?.port()?.toInt()
        val n: Notification = NotificationCompat.Builder(this, CHANNEL)
            .setSmallIcon(android.R.drawable.stat_sys_upload)
            .setContentTitle("Sharing this phone's model")
            .setContentText(lanAddresses().firstOrNull()?.let { "Nearby phones can use http://$it:$port" } ?: "Serving on port $port")
            .setContentIntent(open)
            .setOngoing(true)
            .build()
        val type = if (Build.VERSION.SDK_INT >= 34) ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE else 0
        ServiceCompat.startForeground(this, 1, n, type)
        if (wake == null) {
            wake = (getSystemService(POWER_SERVICE) as PowerManager)
                .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "deduce:mint").apply { acquire() }
        }
        if (wifi == null) {
            @Suppress("DEPRECATION")
            val mode = if (Build.VERSION.SDK_INT >= 29) WifiManager.WIFI_MODE_FULL_LOW_LATENCY else WifiManager.WIFI_MODE_FULL_HIGH_PERF
            wifi = (applicationContext.getSystemService(WIFI_SERVICE) as WifiManager).createWifiLock(mode, "deduce:mint").apply { acquire() }
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        wake?.takeIf { it.isHeld }?.release()
        wifi?.takeIf { it.isHeld }?.release()
        super.onDestroy()
    }

    companion object {
        const val CHANNEL = "phone-mint"
    }
}
