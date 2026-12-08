package com.rvah.tv

import org.json.JSONObject
import uniffi.rvah_android.CompanionAnswer

/**
 * What the companion says became of a stream's addresses, as one line for
 * the log; null from a companion that does not say (one from before these
 * figures), and for what is not a status.
 *
 * Before the file is known the companion's engine counts no dials of its
 * own, so only what Tor made of them is given: how many opened a stream,
 * and Tor's reason for each that did not.
 */
internal fun diallingLine(json: String): String? {
    val o = runCatching { JSONObject(json) }.getOrNull() ?: return null
    val tor = o.optJSONObject("tor_dials") ?: return null
    if (o.isNull("state")) return null
    val outcomes = tor.keys().asSequence().map { it to tor.optLong(it) }
        .sortedWith(compareByDescending<Pair<String, Long>> { it.second }.thenBy { it.first })
        .joinToString(", ") { (what, n) -> "$what $n" }
    val known = "${o.optInt("peers_found")} known"
    // How many of the answers came over an encrypted handshake, from a companion that speaks it.
    val encrypted = if (o.has("dial_encrypted")) " (${o.optInt("dial_encrypted")} encrypted)" else ""
    val own = if (o.isNull("file_bytes")) "" else
        " · ${o.optInt("peers_live")} connected, ${o.optInt("peers_connecting")} dialling, ${o.optInt("peers_queued")} queued, " +
            "${o.optInt("peers_failed")} failed · ${o.optInt("dials")} dials, ${o.optInt("dial_streams")} opened, " +
            "${o.optInt("dial_answers")} answered$encrypted"
    return "dials: $known$own" + if (outcomes.isEmpty()) "" else " · Tor: $outcomes"
}

/**
 * A channel to the companion that writes down, for a debug build's log,
 * what became of a stream's addresses ([diallingLine]): when it has changed,
 * at most every [everyMs] while the stream's status is read, and once more
 * when the stream is stopped, so that a release that was given up leaves
 * its last figures behind. Every call goes through as it is.
 */
internal class DiallingNotes(
    private val inner: CompanionChannel,
    private val nowMs: () -> Long,
    private val everyMs: Long = 10_000,
    private val note: (String) -> Unit,
) : CompanionChannel {
    private var stream: String? = null
    private var last: String? = null
    private var noted: String? = null
    private var notedAtMs: Long? = null

    override fun call(method: String, arg: String): CompanionAnswer {
        if (method == "stop") atStop(arg)?.let(note)
        val answer = inner.call(method, arg)
        if (method == "status" && answer is CompanionAnswer.Json) heard(arg, answer.json)?.let(note)
        return answer
    }

    override fun takeTrouble(): String? = inner.takeTrouble()

    /** The line to write for this reading of [streamId], when there is one to write now. */
    @Synchronized
    private fun heard(streamId: String, json: String): String? {
        val line = diallingLine(json) ?: return null
        if (stream != streamId) {
            stream = streamId
            noted = null
            notedAtMs = null
        }
        last = line
        val now = nowMs()
        val due = notedAtMs?.let { now - it >= everyMs } ?: true
        if (line == noted || !due) return null
        noted = line
        notedAtMs = now
        return line
    }

    /** What [streamId] stood at when it is stopped, unless that was the last line written. */
    @Synchronized
    private fun atStop(streamId: String): String? {
        val line = last?.takeIf { stream == streamId && it != noted } ?: return null
        noted = line
        return "dials at the stop: " + line.removePrefix("dials: ")
    }
}
