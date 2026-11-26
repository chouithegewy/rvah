package com.rvah.tor
import android.app.*
import android.content.*
import android.net.wifi.WifiManager
import android.os.*
import org.json.JSONObject
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

class TorService : Service() {
    private val executor = Executors.newSingleThreadScheduledExecutor()
    private var wake: PowerManager.WakeLock? = null
    private var wifi: WifiManager.WifiLock? = null
    private var idleSince = 0L
    override fun onBind(intent: Intent?) = null
    override fun onCreate() {
        super.onCreate()
        getSystemService(NotificationManager::class.java).createNotificationChannel(NotificationChannel("tor", "Tor streaming", NotificationManager.IMPORTANCE_LOW))
        startForeground(1, notification("Starting"))
        executor.scheduleWithFixedDelay({
            try {
                val core = Core.get(this)
                val streams = JSONObject(core.listJson()).getJSONArray("streams")
                val active = (0 until streams.length()).any { streams.getJSONObject(it).optString("state") != "dead" }
                val now = SystemClock.elapsedRealtime()
                if (active) {
                    idleSince = 0
                    if (wake == null) wake = getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "RVAHTor:stream").apply { acquire() }
                    if (wifi == null) wifi = (applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager).createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "RVAHTor:stream").apply { acquire() }
                } else {
                    releaseLocks()
                    // A host that asked for Tor to be kept running holds off the idle clock, and nothing else:
                    // no wake lock and no Wi-Fi lock are taken for it.
                    if (Warm.held(now)) idleSince = 0
                    else {
                        if (idleSince == 0L) idleSince = now
                        if (now - idleSince >= 300_000) { Core.shutdown(); stopSelf() }
                    }
                }
                val tor = JSONObject(core.torStatusJson())
                getSystemService(NotificationManager::class.java).notify(1, notification(if (active) "Streaming" else if (tor.optBoolean("ready")) "Ready" else "Connecting ${tor.optInt("progress")}%"))
            } catch (_: Exception) { getSystemService(NotificationManager::class.java).notify(1, notification("Unavailable")) }
        }, 0, 1, TimeUnit.SECONDS)
    }
    private fun notification(state: String) = Notification.Builder(this, "tor").setSmallIcon(android.R.drawable.stat_sys_download).setContentTitle("RVAH Tor · $state").setOngoing(true).build()
    @Synchronized private fun releaseLocks() { wake?.let { if (it.isHeld) it.release() }; wifi?.let { if (it.isHeld) it.release() }; wake = null; wifi = null }
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int) = START_NOT_STICKY
    override fun onTimeout(startId: Int, fgsType: Int) { stopSelf(startId) }
    override fun onDestroy() {
        executor.shutdownNow()
        releaseLocks()
        // Native shutdown awaits pending cache cleanup. Keep it off Android's main thread.
        Thread({ Core.shutdown() }, "tor-shutdown").start()
        super.onDestroy()
    }
}
