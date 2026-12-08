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

    /** The time spent in stalls up to [nowMs], one that still lasts among them. */
    fun stalledMs(nowMs: Long): Long = totalMs + (stalledAtMs?.let { nowMs - it } ?: 0)
}

/**
 * Where the addresses a stream knows stand, beside the peers connected:
 * waiting for their turn, being dialled, failed and waiting to be tried
 * again; and of the peers connected, how many let us download ([unchoked])
 * and how many have the whole torrent ([seeding]). A stream that is short
 * with nothing being dialled and many failed is starved by its swarm; one
 * whose connected peers all choke it is waiting for their leave.
 */
data class PeerStanding(val queued: Int, val connecting: Int, val failed: Int, val unchoked: Int, val seeding: Int) {
    companion object {
        /** Null for a companion from before these counts. */
        fun parse(o: JSONObject): PeerStanding? {
            if (!o.has("peers_failed")) return null
            return PeerStanding(
                queued = o.optInt("peers_queued"),
                connecting = o.optInt("peers_connecting"),
                failed = o.optInt("peers_failed"),
                unchoked = o.optInt("peers_unchoked"),
                seeding = o.optInt("peers_seeding"),
            )
        }
    }
}

/** What the companion says of a stream while its player waits. */
data class CompanionRead(
    /**
     * The video the companion holds, whole and checked, from the place the
     * player reads on, in seconds: its `buffered_s`. (Its `read_ahead_s` is
     * how far it means to read, whatever it holds.)
     */
    val heldS: Float,
    /** How close the companion thinks the player is to running dry: `calm`, `short` or `starving`. */
    val urgency: String,
    val peersLive: Int,
    val tunnels: Int,
    val lowStorage: Boolean,
    val standing: PeerStanding? = null,
) {
    companion object {
        /** Null for the companion's error answer, and for anything that is not a status. */
        fun parse(json: String): CompanionRead? {
            val o = runCatching { JSONObject(json) }.getOrNull() ?: return null
            if (o.isNull("state") || o.isNull("buffered_s")) return null
            return CompanionRead(
                heldS = o.optDouble("buffered_s").toFloat(),
                urgency = o.optString("urgency"),
                peersLive = o.optInt("peers_live"),
                tunnels = o.optInt("tunnels"),
                lowStorage = o.optBoolean("low_storage"),
                standing = PeerStanding.parse(o),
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
    /** The companion serves the video. */
    val fromCompanion: Boolean,
    /** Null when the companion does not serve the video, or gave no answer in time. */
    val companion: CompanionRead?,
)

enum class StallCause {
    /** The companion holds no video at the place the player reads: Tor or the peers do not keep up. */
    Swarm,

    /** The companion serves the video and did not say how it stands: it is gone, or hangs. */
    NoAnswer,

    /** The companion holds the video, and the device is short of memory. */
    Memory,

    /** The companion holds the video, yet it did not reach the player in time. */
    Reading,

    /** Not the companion's video: the server or the network. */
    Source,
}

/** Holding less than this, the companion had nothing to give. */
private const val NOTHING_HELD_S = 1f

fun stallCause(s: StallSnapshot): StallCause = when {
    s.fromCompanion && s.companion == null -> StallCause.NoAnswer
    s.companion != null && s.companion.heldS < NOTHING_HELD_S -> StallCause.Swarm
    s.lowMemory -> StallCause.Memory
    s.companion != null -> StallCause.Reading
    else -> StallCause.Source
}

private const val MIB = 1024L * 1024

/** The log's line for stall number [n] as it begins. */
fun stallBegan(n: Int, s: StallSnapshot): String {
    val companion = s.companion?.let {
        val peers = it.standing?.let { standing ->
            val choking = (it.peersLive - standing.unchoked).coerceAtLeast(0)
            "${it.peersLive} peers" + (if (choking > 0) " ($choking choking)" else "") +
                ", ${standing.connecting} dialling, ${standing.queued} queued, ${standing.failed} failed"
        } ?: "${it.peersLive} peers"
        " · companion holds ${tenths((it.heldS * 1000).toLong())} s, ${it.urgency}, $peers, ${it.tunnels} tunnels" +
            if (it.lowStorage) ", low storage" else ""
    }.orEmpty()
    val low = if (s.lowMemory) ", low" else ""
    val cause = when (val c = stallCause(s)) {
        StallCause.NoAnswer -> "no answer from the companion"
        else -> c.name.lowercase(Locale.ROOT)
    }
    return "stall $n at ${clock(s.positionMs)} began: $cause$companion" +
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
