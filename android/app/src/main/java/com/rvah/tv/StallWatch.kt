package com.rvah.tv

import org.json.JSONObject
import java.util.Locale

/**
 * Counts the stalls of one video: the times the player stopped to buffer
 * after the video had started, seeks apart. Called on the main thread, from
 * the player's own state changes.
 */
class StallWatch {
    /** Stalls so far, one that has not ended among them. */
    var count = 0
        private set

    /** The time spent in stalls that have ended. */
    var totalMs = 0L
        private set

    private var started = false
    private var seeking = false
    private var stalledAtMs: Long? = null

    /** The player buffers. True when that is a stall: the video had started, and no seek asked for it. */
    fun buffering(nowMs: Long): Boolean {
        if (!started || stalledAtMs != null) return false
        if (seeking) {
            seeking = false
            return false
        }
        stalledAtMs = nowMs
        count += 1
        return true
    }

    /** The player can play. The length of the stall this ends, if it ends one. */
    fun ready(nowMs: Long): Long? {
        started = true
        // A seek that landed in what was buffered has had its answer.
        seeking = false
        val since = stalledAtMs ?: return null
        stalledAtMs = null
        val lasted = nowMs - since
        totalMs += lasted
        return lasted
    }

    /** The position was moved from outside: the buffering that follows is no stall. */
    fun seeked() {
        seeking = true
    }
}

/** What the companion says of a stream while its player waits. */
data class CompanionRead(
    /** The video the companion holds beyond what the player has read, in seconds. */
    val readAheadS: Float,
    val peersLive: Int,
    val tunnels: Int,
    val lowStorage: Boolean,
) {
    companion object {
        /** Null for the companion's error answer, and for anything that is not a status. */
        fun parse(json: String): CompanionRead? {
            val o = runCatching { JSONObject(json) }.getOrNull() ?: return null
            if (o.isNull("state")) return null
            return CompanionRead(
                readAheadS = o.optDouble("read_ahead_s", 0.0).toFloat(),
                peersLive = o.optInt("peers_live"),
                tunnels = o.optInt("tunnels"),
                lowStorage = o.optBoolean("low_storage"),
            )
        }
    }
}

/** The device and the source at the moment a stall began. */
data class StallSnapshot(
    val positionMs: Long,
    val heapUsedBytes: Long,
    val heapMaxBytes: Long,
    val freeRamBytes: Long,
    /** Android's own word that the device is short of memory. */
    val lowMemory: Boolean,
    /** Null when the companion does not serve the video, or gave no answer. */
    val companion: CompanionRead?,
)

enum class StallCause {
    /** The companion has no video ahead of the player: Tor or the peers do not keep up. */
    Swarm,

    /** The companion holds the video, and the device is short of memory. */
    Memory,

    /** The companion holds the video, yet it did not reach the player in time. */
    Reading,

    /** Not the companion's video: the server or the network. */
    Source,
}

/** Less read-ahead than this, and the companion had nothing to give. */
private const val NOTHING_AHEAD_S = 1f

fun stallCause(s: StallSnapshot): StallCause = when {
    s.companion != null && s.companion.readAheadS < NOTHING_AHEAD_S -> StallCause.Swarm
    s.lowMemory -> StallCause.Memory
    s.companion != null -> StallCause.Reading
    else -> StallCause.Source
}

private const val MIB = 1024L * 1024

/** The log's line for stall number [n] as it begins. */
fun stallBegan(n: Int, s: StallSnapshot): String {
    val companion = s.companion?.let {
        " · companion ${it.readAheadS.toInt()} s ahead, ${it.peersLive} peers, ${it.tunnels} tunnels" +
            if (it.lowStorage) ", low storage" else ""
    }.orEmpty()
    val low = if (s.lowMemory) ", low" else ""
    return "stall $n at ${clock(s.positionMs)} began: ${stallCause(s).name.lowercase(Locale.ROOT)}$companion" +
        " · heap ${s.heapUsedBytes / MIB} of ${s.heapMaxBytes / MIB} MiB · free ${s.freeRamBytes / MIB} MiB$low"
}

/** The log's line for stall number [n] as it ends, with the video's [count] of stalls and their [totalMs]. */
fun stallEnded(n: Int, lastedMs: Long, count: Int, totalMs: Long): String =
    "stall $n ended after ${tenths(lastedMs)} s · $count ${if (count == 1) "stall" else "stalls"}, ${tenths(totalMs)} s in all"

private fun tenths(ms: Long): String = String.format(Locale.ROOT, "%.1f", ms / 1000.0)

/** A position in a video as `m:ss`, or `h:mm:ss` from an hour on. */
fun clock(positionMs: Long): String {
    val s = positionMs / 1000
    return if (s >= 3600) {
        String.format(Locale.ROOT, "%d:%02d:%02d", s / 3600, s % 3600 / 60, s % 60)
    } else {
        String.format(Locale.ROOT, "%d:%02d", s / 60, s % 60)
    }
}
