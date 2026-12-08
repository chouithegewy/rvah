package com.rvah.tor
import android.app.*
import android.content.*
import android.net.wifi.WifiManager
import android.os.*
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

class TorService : Service() {
    private val executor = Executors.newSingleThreadScheduledExecutor()
    private var wake: PowerManager.WakeLock? = null
    private var wifi: WifiManager.WifiLock? = null
    private val tick = ServiceTick(
        streamsJson = { Core.get(this).listJson() },
        // The core the turn's streams came from: after a shutdown there is none, and a status
        // call must not start a new one.
        torStatusJson = { checkNotNull(Core.peek()) { "Tor is shut down" }.torStatusJson() },
        warmHeld = Warm::held,
        holdLocks = { live -> if (live) takeLocks() else releaseLocks() },
        post = { state -> getSystemService(NotificationManager::class.java).notify(1, notification(state)) },
        stop = { Core.shutdown(); stopSelf() },
    )
    override fun onBind(intent: Intent?) = null
    override fun onCreate() {
        super.onCreate()
        getSystemService(NotificationManager::class.java).createNotificationChannel(NotificationChannel("tor", "Tor streaming", NotificationManager.IMPORTANCE_LOW))
        startForeground(1, notification("Starting"))
        executor.scheduleWithFixedDelay({ tick.run(SystemClock.elapsedRealtime()) }, 0, 1, TimeUnit.SECONDS)
    }
    private fun notification(state: String) = Notification.Builder(this, "tor").setSmallIcon(android.R.drawable.stat_sys_download).setContentTitle("RVAH Tor · $state").setOngoing(true).build()
    private fun takeLocks() {
        if (wake == null) wake = getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "RVAHTor:stream").apply { acquire() }
        if (wifi == null) wifi = (applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager).createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "RVAHTor:stream").apply { acquire() }
    }
    @Synchronized private fun releaseLocks() { wake?.let { if (it.isHeld) it.release() }; wifi?.let { if (it.isHeld) it.release() }; wake = null; wifi = null }
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int) = START_NOT_STICKY
    override fun onTimeout(startId: Int, fgsType: Int) { stopSelf(startId) }
    override fun onDestroy() {
        // First: a status posted after Android has removed the notification would stay for good.
        tick.close()
        executor.shutdownNow()
        releaseLocks()
        // Native shutdown awaits pending cache cleanup. Keep it off Android's main thread.
        Thread({ Core.shutdown() }, "tor-shutdown").start()
        super.onDestroy()
    }
}
