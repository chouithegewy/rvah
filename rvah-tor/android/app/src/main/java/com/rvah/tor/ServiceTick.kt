package com.rvah.tor
import org.json.JSONObject

/**
 * The companion service's turn, once a second: the notification says what the companion is
 * doing, the wake and Wi-Fi locks are held while a stream is live, and after five minutes with
 * nothing to do Tor is shut down and the service stopped. The service passes in what a turn
 * calls, and the same monotonic clock that [Warm] is given.
 *
 * Nothing is posted once the service is stopping. Android removes a stopped service's
 * notification, but a post that follows the stop survives the removal and stays for good:
 * a companion that is gone would go on saying "Unavailable".
 */
class ServiceTick(
    private val streamsJson: () -> String,
    private val torStatusJson: () -> String,
    private val warmHeld: (Long) -> Boolean,
    private val holdLocks: (Boolean) -> Unit,
    private val post: (String) -> Unit,
    private val stop: () -> Unit,
) {
    private var idleSince = 0L
    private var closed = false
    fun run(nowMs: Long) {
        if (isClosed()) return
        try {
            val streams = JSONObject(streamsJson()).getJSONArray("streams")
            val active = (0 until streams.length()).any { streams.getJSONObject(it).optString("state") != "dead" }
            holdLocks(active)
            if (active) idleSince = 0
            else {
                // A host that asked for Tor to be kept running holds off the idle clock, and nothing
                // else: no wake lock and no Wi-Fi lock are taken for it.
                if (warmHeld(nowMs)) idleSince = 0
                else {
                    if (idleSince == 0L) idleSince = nowMs
                    // Closed only once stopped: a stop that fails is tried again on the next turn.
                    if (nowMs - idleSince >= IDLE_STOP_MS) { stop(); close(); return }
                }
            }
            val tor = JSONObject(torStatusJson())
            show(if (active) "Streaming" else if (tor.optBoolean("ready")) "Ready" else "Connecting ${tor.optInt("progress")}%")
        } catch (_: Exception) { show("Unavailable") }
    }
    /** No status is posted after this returns, and a turn that starts later does nothing. */
    @Synchronized fun close() { closed = true }
    @Synchronized private fun isClosed() = closed
    @Synchronized private fun show(state: String) { if (!closed) post(state) }
    companion object { const val IDLE_STOP_MS = 300_000L }
}
