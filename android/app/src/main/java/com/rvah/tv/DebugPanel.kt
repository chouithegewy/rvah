package com.rvah.tv

import kotlinx.coroutines.Deferred
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject
import uniffi.rvah_android.CompanionAnswer
import java.util.Locale

/** How often a companion stream's details are read while they are shown. */
internal const val STREAM_DETAILS_EVERY_MS = 1_000L

/** How long the companion is given to say how a stream stands. */
internal const val STREAM_ANSWER_MS = 2_000L

/** One circuit of a companion stream, at one reading. */
internal data class CircuitReading(val id: Long, val peers: Int, val receivedBytes: Long)

/**
 * One reading of a companion stream's status, for the debug display. A
 * companion from before the display leaves out the piece size, the bytes
 * received and the circuits: they read as unknown, nothing and none.
 */
internal data class StreamReading(
    val atMs: Long,
    /** The stream died; [deadReason] is the companion's word for why. */
    val dead: Boolean,
    val deadReason: String?,
    val fileBytes: Long?,
    val pieceBytes: Long?,
    val bitrateBps: Long?,
    val heldS: Double,
    val readAheadS: Double,
    val urgency: String,
    val receivedBytes: Long,
    val wastedBytes: Long,
    val peersLive: Int,
    val peersFound: Int,
    /** Where the addresses stand; null from a companion that does not say. */
    val standing: PeerStanding?,
    val cacheBytes: Long,
    val cacheCapBytes: Long,
    val lowStorage: Boolean,
    val tunnels: Int,
    val swaps: Int,
    val ejected: Int,
    val replacedForBadBlocks: Int,
    val circuits: List<CircuitReading>,
) {
    companion object {
        /** Null for the companion's error answer, and for anything that is not a status. */
        fun parse(json: String, atMs: Long): StreamReading? {
            val o = runCatching { JSONObject(json) }.getOrNull() ?: return null
            if (o.isNull("state")) return null
            fun long(key: String) = if (o.isNull(key)) null else o.optLong(key)
            val circuits = o.optJSONArray("circuits")
            return StreamReading(
                atMs = atMs,
                dead = o.optString("state") == "dead",
                deadReason = if (o.isNull("dead_reason")) null else o.optString("dead_reason"),
                fileBytes = long("file_bytes"),
                pieceBytes = long("piece_bytes"),
                bitrateBps = long("bitrate_bps"),
                heldS = o.optDouble("buffered_s", 0.0),
                readAheadS = o.optDouble("read_ahead_s", 0.0),
                urgency = o.optString("urgency"),
                receivedBytes = o.optLong("received_bytes"),
                wastedBytes = o.optLong("wasted_bytes"),
                peersLive = o.optInt("peers_live"),
                peersFound = o.optInt("peers_found"),
                standing = PeerStanding.parse(o),
                cacheBytes = o.optLong("cache_bytes"),
                cacheCapBytes = o.optLong("cache_cap_bytes"),
                lowStorage = o.optBoolean("low_storage"),
                tunnels = o.optInt("tunnels"),
                swaps = o.optInt("swaps"),
                ejected = o.optInt("tunnels_ejected"),
                replacedForBadBlocks = o.optInt("circuits_replaced_for_bad_blocks"),
                circuits = (0 until (circuits?.length() ?: 0)).mapNotNull { index ->
                    circuits?.optJSONObject(index)?.let {
                        CircuitReading(it.optLong("id"), it.optInt("peers"), it.optLong("received_bytes"))
                    }
                },
            )
        }
    }
}

/** What one look at a companion stream gave. */
internal sealed interface StreamRead {
    data class Status(val reading: StreamReading) : StreamRead

    /** The companion answered, and it no longer has the stream. */
    data object Gone : StreamRead

    /** No answer in time, or none that can be read. */
    data object NoAnswer : StreamRead

    companion object {
        /** [answer] to `status`, read at [atMs]; null when none came. */
        fun of(answer: CompanionAnswer?, atMs: Long): StreamRead {
            val json = (answer as? CompanionAnswer.Json)?.json ?: return NoAnswer
            StreamReading.parse(json, atMs)?.let { return Status(it) }
            val error = runCatching { JSONObject(json) }.getOrNull()?.optJSONObject("error")
            return if (error != null) Gone else NoAnswer
        }
    }
}

/**
 * The clock of a start, as the player screen keeps it: when the try of this
 * release began, when its stream was handed to the player (the file was
 * known), when the first picture showed, and how long a try may take.
 */
internal data class StartClock(
    val tryBeganMs: Long,
    val handedOverMs: Long?,
    val firstPictureMs: Long?,
    val limitMs: Long = COMPANION_START_LIMIT_MS,
)

/** The player's own numbers: what it holds ahead of the picture, the bytes it may hold, its stalls. */
internal data class PlayerNumbers(val bufferedAheadMs: Long, val budgetBytes: Int, val stalls: Int)

/**
 * The debug display of a companion stream: what it is doing, as a few lines
 * of text, from its readings one after the other. It remembers the reading
 * before, for rates, and when each circuit last brought something.
 */
internal class DebugPanel {
    private var before: Pair<Long, Long>? = null
    private val circuits = HashMap<Long, Pair<Long, Long>>()

    /** The lines for what one look gave, at [nowMs] on the clock [clock] is counted on. */
    fun lines(read: StreamRead, nowMs: Long, clock: StartClock, player: PlayerNumbers): List<String> {
        val now = when (read) {
            is StreamRead.Status -> read.reading
            StreamRead.Gone ->
                return listOf(startLine(null, nowMs, clock), "Stream   the RVAH Tor app no longer has this stream")
            StreamRead.NoAnswer ->
                return listOf(startLine(null, nowMs, clock), "Stream   no answer from the RVAH Tor app")
        }
        // A dead stream's numbers are all nothing: shown, they would read as a calm stream without peers.
        if (now.dead) return listOf(startLine(now, nowMs, clock), "Stream   stopped: ${deadSentence(now.deadReason)}")
        val stepS = before?.let { (_, atMs) -> (now.atMs - atMs) / 1000.0 }?.takeIf { it > 0 }
        // A total that fell is a stream that started over: no rate from that.
        val rate = before?.let { (bytes, _) ->
            if (stepS != null && now.receivedBytes > 0 && now.receivedBytes >= bytes) (now.receivedBytes - bytes) / stepS else null
        }
        before = now.receivedBytes to now.atMs

        val lines = mutableListOf(startLine(now, nowMs, clock))
        lines += "Stream   held ${whole(now.heldS)} s · read-ahead ${whole(now.readAheadS)} s · ${now.urgency} · " +
            "player ${player.bufferedAheadMs / 1000} s of ${player.budgetBytes / MIB} MiB · ${player.stalls} stalls"
        val needs = now.bitrateBps?.let { ", needs ${decimals(it / 8.0 / MIB, 1)}" }.orEmpty()
        lines += "Network  ${mibPerS(rate, 1)} MiB/s in$needs · thrown away ${whole(now.wastedBytes.toDouble() / MIB)} MiB · " +
            "${now.peersLive} peers connected · ${now.peersFound} addresses known"
        // What became of the addresses that are not connected, and whether
        // the peers that are let us download: a stream with two peers of
        // seventy addresses is starved by its swarm when the rest failed,
        // and by this app when they were never dialled.
        now.standing?.let { standing ->
            val choking = (now.peersLive - standing.unchoked).coerceAtLeast(0)
            lines += "Peers    ${now.peersLive} connected, $choking choking us · ${standing.seeding} with the whole file · " +
                "${standing.connecting} being dialled · ${standing.queued} queued · ${standing.failed} failed, to be tried again"
        }
        lines += "Storage  cache ${whole(now.cacheBytes.toDouble() / MIB)} of ${whole(now.cacheCapBytes.toDouble() / MIB)} MiB" +
            if (now.lowStorage) " · low storage" else ""
        // How many there are and how many of them carry a peer: a circuit that was
        // closed is gone from the list below, and the one opened in its place is at
        // the end of it under a new number.
        // (A companion from before the display names no circuits: nothing is said of
        // their peers then.)
        val carrying = if (now.circuits.isEmpty()) "" else ", ${now.circuits.count { it.peers > 0 }} with a peer"
        lines += "Circuits ${now.tunnels} open$carrying · " +
            "${now.ejected} closed as idle · ${now.replacedForBadBlocks} for bad blocks · all swapped ${now.swaps} times"

        val cells = now.circuits.map { circuit ->
            val seen = circuits[circuit.id]
            val cell = when {
                // Not seen before, or counting from the start again.
                seen == null || circuit.receivedBytes < seen.first -> "new"
                circuit.receivedBytes > seen.first ->
                    if (stepS != null) mibPerS((circuit.receivedBytes - seen.first) / stepS, 2) else "new"
                circuit.peers == 0 -> ".."
                now.atMs - seen.second >= QUIET_AFTER_MS -> "--"
                else -> "0.00"
            }
            val changedMs = if (seen != null && seen.first == circuit.receivedBytes) seen.second else now.atMs
            circuits[circuit.id] = circuit.receivedBytes to changedMs
            "${circuit.id.toString().padStart(3)} ${cell.padEnd(4)}"
        }
        circuits.keys.retainAll(now.circuits.map { it.id }.toSet())
        cells.chunked(PER_LINE).forEach { row -> lines += row.joinToString(" ").trimEnd() }
        return lines
    }

    private fun startLine(now: StreamReading?, nowMs: Long, clock: StartClock): String {
        val first = clock.firstPictureMs
        var line = if (first != null) {
            "Start    first picture after ${(first - clock.tryBeganMs) / 1000} s"
        } else {
            "Start    ${(nowMs - clock.tryBeganMs) / 1000} s of ${clock.limitMs / 1000}"
        }
        clock.handedOverMs?.let { line += " · file known after ${(it - clock.tryBeganMs) / 1000} s" }
        now?.fileBytes?.let { line += " · ${decimals(it.toDouble() / MIB / 1024, 1)} GiB" }
        now?.pieceBytes?.let { line += if (it >= MIB) " · pieces ${it / MIB} MiB" else " · pieces ${it / 1024} KiB" }
        now?.bitrateBps?.let { line += " · ${decimals(it / 1e6, 1)} Mbit/s" }
        return line
    }

    private companion object {
        const val MIB = 1024L * 1024
        /** A circuit with peers that brought nothing for this long shows as quiet. */
        const val QUIET_AFTER_MS = 5_000L
        /** Circuits shown on one line. */
        const val PER_LINE = 8

        fun decimals(value: Double, places: Int) = String.format(Locale.US, "%.${places}f", value)
        fun whole(value: Double) = decimals(value, 0)
        /** Bytes a second as MiB a second; a dash for none. */
        fun mibPerS(rate: Double?, places: Int) = rate?.let { decimals(it / MIB, places) } ?: "—"
    }
}

/**
 * While [shown] says the details are wanted, [ask] how the stream stands
 * every [everyMs] and hand [show] the lines for it; when they are no longer
 * wanted, hand it none, once. Runs until it is cancelled.
 *
 * [ask] is given [answerMs]. One that has not answered by then is not
 * asked again until it has, so that calls to a companion that hangs do not
 * pile up; the lines say meanwhile that no answer came.
 */
internal suspend fun watchStreamDetails(
    ask: suspend () -> StreamRead,
    shown: () -> Boolean,
    clock: () -> StartClock,
    player: () -> PlayerNumbers,
    nowMs: () -> Long,
    show: (List<String>) -> Unit,
    everyMs: Long = STREAM_DETAILS_EVERY_MS,
    answerMs: Long = STREAM_ANSWER_MS,
): Unit = coroutineScope {
    val panel = DebugPanel()
    var pending: Deferred<StreamRead>? = null
    var showing = false
    while (true) {
        if (shown()) {
            val asked = pending?.takeIf { it.isActive } ?: async { ask() }
            pending = asked
            val read = withTimeoutOrNull(answerMs) { asked.await() } ?: StreamRead.NoAnswer
            show(panel.lines(read, nowMs(), clock(), player()))
            showing = true
        } else if (showing) {
            show(emptyList())
            showing = false
        }
        delay(everyMs)
    }
}
